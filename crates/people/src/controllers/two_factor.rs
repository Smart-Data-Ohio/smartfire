//! `app/controllers/two_factor`: domain writes are transactional; page rendering stays separate.
use super::auth::{self, ResponseMode};
use crate::app::AppCtx;
use crate::authentication::SignInProof;
use crate::concerns::{self, Before, current_session, require_current_user};
use campfire_api_types::{TwoFactorSetupResponse, TwoFactorSetupState, TwoFactorSetupSubmission};
use campfire_db::models::audit_log::{Actor, AuditLog, Context, NewAuditLog, Target};
use campfire_db::{TwoFactorCredential, Tx, User};
use campfire_kit::{
    Cookie, Ctx, Error, RateLimit, Redirect, Result, SameSite, StatusCode, format, halt,
};
use jiff::SignedDuration;
use rails_compat::{ar_encryption::ArEncryption, totp};
use serde_json::json;

pub fn audit_context(c: &Ctx) -> Result<Context> {
    Ok(Context {
        actor: concerns::current_user(c).map(Actor::from),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_string),
    })
}
fn scalar(c: &Ctx, name: &'static str) -> String {
    c.params
        .get(name)
        .and_then(|p| p.to_s())
        .unwrap_or_default()
}
fn profile(c: &mut Ctx, mode: ResponseMode) -> Result {
    mode.navigate(c, &c.url_for("/users/me/profile"))
}
/// IP and per-user limits share the app's WS4 in-process store, as Rails does. Without a user only
/// the IP limit applies, so visitors don't use up one another's tries.
fn limited(
    c: &mut Ctx,
    scope: &'static str,
    name: &'static str,
    user_id: Option<i64>,
) -> Result<bool> {
    let ip = RateLimit::new(scope, 10, SignedDuration::from_mins(3));
    let user = RateLimit::new(scope, 10, SignedDuration::from_mins(15)).named(name);
    if c.rate_limited(&ip, None)? {
        return Ok(true);
    }
    match user_id {
        Some(id) => c.rate_limited(&user, Some(&id.to_string())),
        None => Ok(false),
    }
}
pub fn no_store(c: &mut Ctx) {
    c.no_store();
    c.headers.insert("pragma", "no-cache".parse().unwrap());
}

/// `GET /two_factor_setup`: a page navigation goes to the SPA's setup screen
/// (`/app/two_factor/setup`) once its before-actions pass; a JSON request gets the setup state.
pub async fn setup_show(c: &mut Ctx) -> Result {
    let mode = setup_mode(c)?;
    if mode == ResponseMode::Html {
        setup_shell_before(c).await?;
        return concerns::redirect_to_signed_out_spa(c, "/app/two_factor/setup", StatusCode::FOUND);
    }
    auth::before_actions(c, "two_factor/setups#show", Before::default(), mode).await?;
    ensure_human(c)?;
    no_store(c);
    if enabled(c).await? {
        return profile(c, mode);
    }
    render_setup(c, StatusCode::OK).await
}

/// The SPA's setup screen (`/app/two_factor/setup`) behind the retained page's before-actions:
/// signed in, a person, not yet enrolled (an enrolled account goes to its profile, as the
/// retained page sends it). It shares the retained page's endpoint, so the enrollment gate lets
/// it through exactly as it does `/two_factor_setup`, and nothing else under `/app`.
pub async fn setup_shell_before(c: &mut Ctx) -> Result<()> {
    auth::before_actions(
        c,
        "two_factor/setups#show",
        Before::default(),
        ResponseMode::Html,
    )
    .await?;
    ensure_human(c)?;
    no_store(c);
    if enabled(c).await? {
        return halt(profile(c, ResponseMode::Html)?);
    }
    Ok(())
}

fn setup_mode(c: &mut Ctx) -> Result<ResponseMode> {
    Ok(if concerns::sudo::json_request(c)? {
        ResponseMode::Json
    } else {
        ResponseMode::Html
    })
}

pub async fn setup_show_json(c: &mut Ctx) -> Result {
    c.params
        .insert("format", campfire_kit::Param::Str("json".into()));
    let result = setup_show(c).await;
    complete_setup(c, result)
}

pub async fn setup_create_json(c: &mut Ctx) -> Result {
    c.params
        .insert("format", campfire_kit::Param::Str("json".into()));
    let result = setup_create(c).await;
    complete_setup(c, result)
}

fn complete_setup(c: &mut Ctx, result: Result) -> Result {
    if let Err(Error::Halt(response)) = &result
        && response.status == StatusCode::UNAUTHORIZED
        && matches!(response.body, campfire_kit::response::Body::Empty)
    {
        return auth::json(
            c,
            response.status,
            &TwoFactorSetupResponse::Navigate {
                location: c.url_for("/app/session/new"),
            },
        );
    }
    auth::complete(c, result)
}

/// `POST /two_factor_setup`. A code posted from the retained setup page goes, unread, to the
/// SPA's security settings; a JSON request enrolls.
pub async fn setup_create(c: &mut Ctx) -> Result {
    let mode = setup_mode(c)?;
    if mode == ResponseMode::Html {
        return concerns::redirect_to_signed_out_spa(c, SECURITY_SETTINGS, StatusCode::SEE_OTHER);
    }
    auth::before_actions(c, "two_factor/setups#create", Before::default(), mode).await?;
    let user = require_current_user(c)?.clone();
    if limited(c, "two_factor/setups", "per-user", Some(user.id))? {
        no_store(c);
        if enabled(c).await? {
            return profile(c, mode);
        }
        c.flash()
            .now("alert", "Too many attempts. Try again in a few minutes.");
        return render_setup(c, StatusCode::TOO_MANY_REQUESTS).await;
    }
    ensure_human(c)?;
    no_store(c);
    if mode == ResponseMode::Json {
        match auth::body::<TwoFactorSetupSubmission>(c).await {
            Ok(body) => c.params.insert("code", campfire_kit::Param::Str(body.code)),
            Err(Error::Halt(_)) => {
                c.flash().now("alert", "The request body isn't valid.");
                return render_setup(c, StatusCode::UNPROCESSABLE_ENTITY).await;
            }
            Err(error) => return Err(error),
        }
    }
    let session_id = current_session(c)
        .ok_or(Error::Status(StatusCode::UNAUTHORIZED))?
        .id;
    let code = scalar(c, "code");
    let audit = audit_context(c)?;
    let target = Target::from(&user);
    let outcome = crate::authentication::enroll(
        &c.app().db,
        user,
        session_id,
        concerns::current_push_endpoint(c),
        c.app().ar_encryption.clone(),
        code,
    )
    .await
    .map_err(Error::internal)?;
    match outcome {
        crate::authentication::Enrollment::SessionGone => halt(c.head(StatusCode::UNAUTHORIZED)),
        crate::authentication::Enrollment::Enabled => profile(c, mode),
        crate::authentication::Enrollment::Wrong => {
            c.flash().now(
                "alert",
                "That code didn't work. Check your authenticator app and try again.",
            );
            render_setup(c, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        crate::authentication::Enrollment::Confirmed {
            codes,
            signed_out,
            session,
        } => {
            let session_id = session.id;
            c.set_current(concerns::CurrentSession(*session));
            let now = c.now();
            // Enrollment refreshes sudo this session already holds, or grants the window a
            // credentialed sign-in deferred to it. A transfer sign-in earns none here.
            let held = concerns::session_keys::sudo_verified_for_session(
                c.session(),
                Some(session_id),
                now,
            );
            let deferred = concerns::session_keys::take_deferred_sudo(c.session(), session_id, now);
            if held || deferred {
                concerns::session_keys::mark_sudo_verified_for_session(
                    c.session(),
                    session_id,
                    now,
                );
            }
            // SetupsController#create records the audit after saving enrollment,
            // backup codes and session verification. An audit failure keeps those
            // writes. Session revocation and its durable jobs still commit together.
            c.app()
                .db
                .write(move |tx| {
                    AuditLog::record(
                        tx,
                        NewAuditLog {
                            action: "two_factor.enable".into(),
                            target: Some(target),
                            changes: (signed_out > 0)
                                .then(|| json!({"signed_out_other_devices":signed_out})),
                            ..Default::default()
                        },
                        &audit,
                    )?;
                    Ok(())
                })
                .await
                .map_err(Error::internal)?;
            let continue_url = concerns::post_authenticating_url(c).await?;
            auth::json(
                c,
                StatusCode::OK,
                &TwoFactorSetupResponse::RecoveryCodes {
                    codes,
                    signed_out,
                    continue_url,
                },
            )
        }
    }
}
fn ensure_human(c: &mut Ctx) -> Result<()> {
    if !require_current_user(c)?.requires_two_factor() {
        return halt(c.redirect_to(&c.url_for("/"))?);
    }
    Ok(())
}
async fn enabled(c: &Ctx) -> Result<bool> {
    let id = require_current_user(c)?.id;
    c.app()
        .db
        .read(move |conn| Ok(TwoFactorCredential::for_user(conn, id)?.is_some_and(|v| v.enabled())))
        .await
        .map_err(Error::internal)
}
/// The setup state as JSON: a fresh secret, its QR code and manual key, and any alert.
async fn render_setup(c: &mut Ctx, status: StatusCode) -> Result {
    let session_id = current_session(c)
        .ok_or(Error::Status(StatusCode::UNAUTHORIZED))?
        .id;
    let email = require_current_user(c)?
        .email_address
        .clone()
        .unwrap_or_default();
    let secrets = c.app().secrets.clone();
    let secret = c
        .app()
        .db
        .write(move |tx| {
            crate::authentication::setup_secret(tx, &ArEncryption::new(&secrets), session_id)
        })
        .await
        .map_err(Error::internal)?;
    let uri = totp::provisioning_uri(&secret, &email);
    let qr = super::qr_code::two_factor_svg(&uri)
        .ok_or_else(|| Error::internal(anyhow::anyhow!("provisioning URI too large")))?;
    let key = secret
        .chars()
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ");
    let setup = TwoFactorSetupState {
        secret,
        manual_key: key,
        otpauth_uri: uri,
        qr_svg: qr,
    };
    let response = match c.flash().alert().map(str::to_owned) {
        Some(message) => TwoFactorSetupResponse::Error { message, setup },
        None => TwoFactorSetupResponse::Ready { setup },
    };
    auth::json(c, status, &response)
}

pub async fn begin_session_response(
    c: &mut Ctx,
    user: User,
    method: &str,
    proof: Option<SignInProof>,
    mode: ResponseMode,
) -> Result {
    let return_url = concerns::post_authenticating_url(c).await?;
    let user_id = user.id;
    let enabled = c
        .app()
        .db
        .read(move |conn| user_enabled(conn, user_id))
        .await
        .map_err(Error::internal)?;
    let token = if enabled {
        c.cookies.signed("two_factor_remember")
    } else {
        None
    };
    let factor = token.as_ref().map(|_| "remembered_device");
    let started = if enabled && token.is_none() {
        concerns::SessionStart::ChallengeRequired
    } else {
        concerns::start_sign_in_session_for(
            c,
            user.clone(),
            proof.clone(),
            token,
            credentialed(method),
        )
        .await?
    };
    match started {
        concerns::SessionStart::Started(_) => sign_in_audit(c, user, method.into(), factor).await?,
        concerns::SessionStart::SignInInvalid => return restart_sign_in(c, mode),
        concerns::SessionStart::ChallengeRequired => {
            let now = c.now();
            c.session()
                .insert(concerns::session_keys::RETURN_TO_KEY, return_url);
            concerns::session_keys::stash_two_factor_pending(c.session(), user_id, method, now);
            concerns::session_keys::stash_two_factor_pending_proof(c.session(), proof);
            return mode.challenge(c);
        }
    }
    let return_url = concerns::post_authentication_destination(c, return_url).await?;
    mode.signed_in(c, &return_url)
}
/// Sign-in methods that prove a credential and so earn the post-login sudo window. A transfer
/// link, an unknown method, or any method added later fails closed.
fn credentialed(method: &str) -> bool {
    matches!(method, crate::authentication::PASSWORD_SIGN_IN | "google")
}
/// Return to sign in when its first factor or pending challenge is no longer valid.
fn restart_sign_in(c: &mut Ctx, mode: ResponseMode) -> Result {
    concerns::session_keys::clear_two_factor_pending(c.session());
    mode.navigate(c, &c.url_for("/app/session/new"))
}
fn user_enabled(conn: &campfire_db::Connection, user_id: i64) -> campfire_db::Result<bool> {
    Ok(TwoFactorCredential::for_user(conn, user_id)?.is_some_and(|v| v.enabled()))
}
async fn sign_in_audit(
    c: &Ctx,
    user: User,
    method: String,
    factor: Option<&'static str>,
) -> Result<()> {
    let context = audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            crate::authentication::record_sign_in(tx, &user, &method, factor, &context)
        })
        .await
        .map_err(Error::internal)
}
async fn pending(c: &mut Ctx, mode: ResponseMode) -> Result<User> {
    concerns::restore_authentication(c).await?;
    if concerns::signed_in(c) {
        return halt(mode.navigate(c, &c.url_for("/"))?);
    }
    if let Some(user) = concerns::two_factor_pending_user(c).await? {
        let id = user.id;
        if c.app()
            .db
            .read(move |conn| user_enabled(conn, id))
            .await
            .map_err(Error::internal)?
        {
            return Ok(user);
        }
    }
    concerns::session_keys::clear_two_factor_pending(c.session());
    halt(mode.navigate(c, &c.url_for("/app/session/new"))?)
}
/// `GET /two_factor_challenge`: the challenge page is the SPA's (`/app/two_factor/challenge`).
pub async fn challenge_show(c: &mut Ctx) -> Result {
    auth::before_actions(
        c,
        "two_factor/challenges#show",
        Before::default().allow_unauthenticated_access(),
        ResponseMode::Html,
    )
    .await?;
    // As the retained page, which answered only HTML.
    c.respond_to(&[&format::HTML])?;
    concerns::redirect_to_signed_out_spa(c, "/app/two_factor/challenge", StatusCode::FOUND)
}

pub async fn challenge_show_json(c: &mut Ctx) -> Result {
    let result = challenge_show_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

async fn challenge_show_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    auth::before_actions(
        c,
        "two_factor/challenges#show",
        Before::default().allow_unauthenticated_access(),
        mode,
    )
    .await?;
    pending(c, mode).await?;
    no_store(c);
    render_challenge(c, StatusCode::OK, mode).await
}
/// A code posted from the retained challenge page goes, unchecked, to the SPA's challenge page:
/// no attempt is counted and the pending sign-in stays as it was.
pub async fn challenge_create(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, "/app/two_factor/challenge", StatusCode::SEE_OTHER)
}

pub async fn challenge_create_json(c: &mut Ctx) -> Result {
    let result = challenge_create_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

/// Records that the person waiting at the challenge is out of tries, once per window.
async fn record_limited_challenge(c: &mut Ctx, user: &User) -> Result<()> {
    let recorded = RateLimit::new("two_factor/challenges", 1, SignedDuration::from_mins(15));
    if c.rate_limited(&recorded.named("audit"), Some(&user.id.to_string()))? {
        return Ok(());
    }
    let method = concerns::session_keys::two_factor_pending_method(c.session());
    let mut context = audit_context(c)?;
    context.actor = Some(Actor::from(user));
    c.app()
        .db
        .write(move |tx| {
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "sign_in.two_factor.failure".into(),
                    changes: Some(json!({"method":method,"rate_limited":true})),
                    ..Default::default()
                },
                &context,
            )?;
            Ok(())
        })
        .await
        .map_err(Error::internal)
}

async fn challenge_create_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    auth::before_actions(
        c,
        "two_factor/challenges#create",
        Before::default().allow_unauthenticated_access(),
        mode,
    )
    .await?;
    let body = if mode == ResponseMode::Json {
        Some(auth::body::<campfire_api_types::ChallengeSubmission>(c).await)
    } else {
        None
    };
    let now = c.now();
    let id = concerns::session_keys::two_factor_pending_user_id(c.session(), now);
    if limited(c, "two_factor/challenges", "per-user", id)? {
        no_store(c);
        if let Some(user) = concerns::two_factor_pending_user(c).await? {
            record_limited_challenge(c, &user).await?;
        }
        c.flash()
            .now("alert", "Too many attempts. Try again in a few minutes.");
        return render_challenge(c, StatusCode::TOO_MANY_REQUESTS, mode).await;
    }
    let user = pending(c, mode).await?;
    if let Some(body) = body {
        let body = body?;
        c.params.insert("code", campfire_kit::Param::Str(body.code));
        c.params.insert(
            "remember_device",
            campfire_kit::Param::Str(if body.remember_device { "1" } else { "0" }.into()),
        );
    }
    no_store(c);
    let user_id = user.id;
    let code = scalar(c, "code");
    let method = concerns::session_keys::two_factor_pending_method(c.session());
    let grant_sudo = credentialed(&method);
    let proof = concerns::session_keys::two_factor_pending_proof(c.session());
    let mut context = audit_context(c)?;
    context.actor = Some(Actor::from(&user));
    let secrets = c.app().secrets.clone();
    let encryption = c.app().ar_encryption.clone();
    let notify_lockout = c.app().mail.config.two_factor_configured();
    let notify_new_sign_in = c.app().mail.config.security_configured();
    let remember_device = c.param_str("remember_device") == Some("1");
    let existing_device_id = c.cookies.signed("device_id");
    let device_id = existing_device_id
        .clone()
        .unwrap_or_else(concerns::new_device_id);
    #[cfg(feature = "test-support")]
    crate::authentication::test_hooks::run(
        &crate::authentication::test_hooks::BEFORE_SESSION_WRITE,
    )
    .await;
    let outcome = c
        .app()
        .db
        .write(move |tx| {
            crate::authentication::challenge(
                tx,
                &secrets,
                &encryption,
                crate::authentication::ChallengeSignIn {
                    user_id,
                    proof: proof.as_ref(),
                    code: &code,
                    method: &method,
                    device_id: &device_id,
                    remember_device,
                    notify_lockout,
                    notify_new_sign_in,
                },
                &context,
            )
        })
        .await
        .map_err(Error::internal)?;
    match outcome {
        crate::authentication::Challenge::Gone => restart_sign_in(c, mode),
        crate::authentication::Challenge::Accepted {
            session,
            remembered,
        } => {
            concerns::session_keys::clear_two_factor_pending(c.session());
            if existing_device_id.is_none()
                && let Some(device_id) = &session.device_id
            {
                concerns::set_device_cookie(c, device_id)?;
            }
            concerns::complete_sign_in(c, *session, user, grant_sudo).await?;
            if let Some(remembered) = remembered {
                c.cookies.set_signed(
                    "two_factor_remember",
                    Cookie::new(remembered.token)
                        .expires(remembered.expires_at.jiff())
                        .httponly()
                        .secure()
                        .same_site(Some(SameSite::Lax)),
                )?;
            }
            let location = concerns::post_authenticating_url(c).await?;
            mode.signed_in(c, &location)
        }
        crate::authentication::Challenge::Wrong => {
            c.flash().now(
                "alert",
                "That code didn't work. Check your authenticator app or try a backup code.",
            );
            render_challenge(c, StatusCode::UNPROCESSABLE_ENTITY, mode).await
        }
        crate::authentication::Challenge::Locked(minutes) => {
            c.flash().now(
                "alert",
                format!(
                    "Too many wrong codes. Try again in {minutes} {}.",
                    if minutes == 1 { "minute" } else { "minutes" }
                ),
            );
            render_challenge(c, StatusCode::TOO_MANY_REQUESTS, mode).await
        }
    }
}
async fn render_challenge(c: &mut Ctx, status: StatusCode, mode: ResponseMode) -> Result {
    if mode == ResponseMode::Html {
        return concerns::redirect_to_signed_out_spa(
            c,
            "/app/two_factor/challenge",
            StatusCode::FOUND,
        );
    }
    let alert = c.flash().alert().map(str::to_owned);
    match alert {
        Some(message) => auth::field_error(c, status, "code", &message),
        None => auth::json(
            c,
            status,
            &campfire_api_types::AuthResponse::SecondFactorRequired {
                challenge: auth::challenge_state(),
            },
        ),
    }
}
/// A passed management confirmation. A Google step-up must also be spent by the write it
/// confirms ([`Confirmation::spend`]): requests carrying the same cookie each hold a copy.
enum Confirmation {
    Credential,
    Google(concerns::session_keys::GoogleReauthentication),
}
impl Confirmation {
    /// Spends the confirmation with the protected write; `false` when a committed write has
    /// already spent it or this process never issued it (say, before a restart), and the caller
    /// then changes nothing.
    fn spend(&self, tx: &mut Tx<'_>) -> bool {
        match self {
            Self::Credential => true,
            Self::Google(step_up) => tx.spend_confirmation(&step_up.token),
        }
    }
}
async fn reauthenticated(
    c: &mut Ctx,
    user: &User,
    reauth: Option<&str>,
) -> Result<Option<Confirmation>> {
    Ok(match reauth {
        Some(value) => credential_confirmed(c, user, value)
            .await?
            .then_some(Confirmation::Credential),
        None => {
            let now = c.now();
            let session_id = current_session(c).map(|session| session.id);
            concerns::session_keys::consume_google_reauthentication_for(
                c.session(),
                user.id,
                session_id,
                now,
            )
            .map(Confirmation::Google)
        }
    })
}
/// An authenticator code or the password.
async fn credential_confirmed(c: &mut Ctx, user: &User, value: &str) -> Result<bool> {
    let value = value.to_owned();
    if value.chars().all(char::is_whitespace) {
        return Ok(false);
    }
    let length = value.chars().count();
    if (6..=10).contains(&length)
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || totp::ruby_code_whitespace(ch))
    {
        let id = user.id;
        let code = value.clone();
        let secrets = c.app().secrets.clone();
        if c.app()
            .db
            .write(move |tx| {
                match TwoFactorCredential::for_user(tx.conn(), id)?.filter(|c| c.enabled()) {
                    Some(mut credential) => {
                        credential.verify_code(tx, &ArEncryption::new(&secrets), &code)
                    }
                    None => Ok(false),
                }
            })
            .await
            .map_err(Error::internal)?
        {
            return Ok(true);
        }
    }
    let user = user.clone();
    tokio::task::spawn_blocking(move || user.authenticate(&value))
        .await
        .map_err(Error::internal)
}
/// The classic confirmation refusal, independent of the transport.
fn reauthentication_alert(user: &User) -> &'static str {
    if user.password_digest.as_ref().is_none_or(|s| s.is_empty()) {
        "Enter your authenticator code or confirm with Google to continue."
    } else {
        "Enter your authenticator code or password to continue."
    }
}

/// Management outcomes for the account JSON API.
pub enum ManagementOutcome {
    Notice(&'static str),
    Alert(&'static str),
    RateLimited,
    NotEnabled,
    NotHuman,
    Codes(Vec<String>),
}

/// The exact classic rate-limit alert.
pub const RATE_ALERT: &str = "Too many attempts. Try again in a few minutes.";

/// The SPA's security settings, which manage two-step sign-in through the account JSON API.
const SECURITY_SETTINGS: &str = "/app/settings/security";

/// `POST /two_factor_backup_codes` from the retained profile goes, unread, to the SPA's security
/// settings: no codes are replaced.
pub async fn backup_create(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, SECURITY_SETTINGS, StatusCode::SEE_OTHER)
}

/// New backup codes, including classic limits, confirmation and cache headers.
pub async fn regenerate_backup_codes(
    c: &mut Ctx,
    user: User,
    reauth: Option<&str>,
) -> Result<ManagementOutcome> {
    if limited(c, "two_factor/backup_codes", "per-user", Some(user.id))? {
        return Ok(ManagementOutcome::RateLimited);
    }
    no_store(c);
    if !enabled(c).await? {
        return Ok(ManagementOutcome::NotEnabled);
    }
    let refused = ManagementOutcome::Alert(reauthentication_alert(&user));
    let Some(confirmation) = reauthenticated(c, &user, reauth).await? else {
        return Ok(refused);
    };
    let context = audit_context(c)?;
    let codes = c
        .app()
        .db
        .write(move |tx| {
            if !confirmation.spend(tx) {
                return Ok(None);
            }
            crate::authentication::regenerate_backups(tx, &user, &context).map(Some)
        })
        .await
        .map_err(Error::internal)?;
    Ok(codes.map_or(refused, ManagementOutcome::Codes))
}

/// `DELETE /two_factor_setup` from the retained profile goes, unread, to the SPA's security
/// settings: two-step sign-in stays on.
pub async fn setup_destroy(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, SECURITY_SETTINGS, StatusCode::SEE_OTHER)
}

/// Disable enrollment, replace Current.session and delete the remember cookie exactly once.
pub async fn disable_two_factor(
    c: &mut Ctx,
    user: User,
    reauth: Option<&str>,
) -> Result<ManagementOutcome> {
    if limited(c, "two_factor/setups", "per-user-destroy", Some(user.id))? {
        return Ok(ManagementOutcome::RateLimited);
    }
    if !user.requires_two_factor() {
        return Ok(ManagementOutcome::NotHuman);
    }
    if !enabled(c).await? {
        return Ok(ManagementOutcome::NotEnabled);
    }
    let refused = ManagementOutcome::Alert(reauthentication_alert(&user));
    let Some(confirmation) = reauthenticated(c, &user, reauth).await? else {
        return Ok(refused);
    };
    let context = audit_context(c)?;
    let session = current_session(c)
        .cloned()
        .ok_or(Error::Status(StatusCode::UNAUTHORIZED))?;
    let session = c
        .app()
        .db
        .write(move |tx| {
            if !confirmation.spend(tx) {
                return Ok(None);
            }
            crate::authentication::disable(tx, &user, session, &context).map(Some)
        })
        .await
        .map_err(Error::internal)?;
    let Some(session) = session else {
        return Ok(refused);
    };
    c.set_current(concerns::CurrentSession(session));
    c.cookies.delete("two_factor_remember");
    Ok(ManagementOutcome::Notice(
        "Two-step sign-in is off. Set it up again to keep signing in.",
    ))
}

/// `DELETE /two_factor_remembered_devices/:id` from the retained profile goes, unread, to the SPA's
/// security settings: the device stays remembered.
pub async fn device_destroy(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, SECURITY_SETTINGS, StatusCode::SEE_OTHER)
}
/// `DELETE /two_factor_remembered_devices`, as [`device_destroy`].
pub async fn device_destroy_all(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, SECURITY_SETTINGS, StatusCode::SEE_OTHER)
}

/// Forget one owned device or all of them, with the classic confirmation and limits.
pub async fn forget_devices(
    c: &mut Ctx,
    user: User,
    reauth: Option<&str>,
    id: Option<i64>,
    all: bool,
) -> Result<ManagementOutcome> {
    if limited(
        c,
        "two_factor/remembered_devices",
        "per-user",
        Some(user.id),
    )? {
        return Ok(ManagementOutcome::RateLimited);
    }
    let refused = ManagementOutcome::Alert(reauthentication_alert(&user));
    let Some(confirmation) = reauthenticated(c, &user, reauth).await? else {
        return Ok(refused);
    };
    let context = audit_context(c)?;
    let spent = c
        .app()
        .db
        .write(move |tx| {
            if !confirmation.spend(tx) {
                return Ok(false);
            }
            crate::authentication::revoke_devices(tx, &user, id, all, &context)?;
            Ok(true)
        })
        .await
        .map_err(Error::internal)?;
    if !spent {
        return Ok(refused);
    }
    let notice = if all {
        "All devices forgotten. Every browser will ask for a code at next sign-in."
    } else {
        "Device forgotten. It will ask for a code at next sign-in."
    };
    Ok(ManagementOutcome::Notice(notice))
}

pub async fn reauthentication_create(c: &mut Ctx) -> Result {
    concerns::before_actions(c, Before::default()).await?;
    let id = require_current_user(c)?.id;
    if limited(c, "two_factor/reauthentications", "per-user", Some(id))? {
        return google_reauth_alert(c, RATE_ALERT).await;
    }
    if let Some(adapter) = c.app().two_factor.google()
        && linked_subject(c, id).await?.is_some()
    {
        let response = adapter.start(c, id)?;
        // The flow belongs to the database session that started it.
        let session_id = current_session(c).map(|session| session.id);
        let key = crate::integrations::google::sign_in::FLOW_SESSION_KEY;
        if let Some(mut flow) = c.session().get(key).cloned() {
            flow["session_id"] = json!(session_id);
            c.session().insert(key, flow);
        }
        return Ok(response);
    }
    google_reauth_alert(c, "Google confirmation needs a linked Google account.").await
}
async fn linked_subject(c: &Ctx, id: i64) -> Result<Option<String>> {
    use rusqlite::OptionalExtension;
    c.app()
        .db
        .read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT subject FROM google_identities WHERE user_id=? LIMIT 1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await
        .map_err(Error::internal)
}
async fn reauth_profile(c: &Ctx) -> campfire_kit::Result<&'static str> {
    if let Some(user) = concerns::current_user(c)
        && concerns::next_ui(c, user).await?
    {
        return Ok("/app/settings/security");
    }
    Ok("/users/me/profile")
}
async fn google_reauth_alert(c: &mut Ctx, alert: &str) -> Result {
    let path = reauth_profile(c).await?;
    c.redirect_to_with(
        &c.url_for(path),
        Redirect {
            alert: Some(alert.into()),
            ..Default::default()
        },
    )
}
/// Trusted callback only: WS14 has consumed the flow and verified the signature, audience,
/// issuer, expiry, domain, nonce and issuance time. `flow_user_id` and `flow_session_id` belong
/// to that flow; a flow started by another member or database session has expired.
#[allow(dead_code)]
pub async fn finish_google_reauthentication(
    c: &mut Ctx,
    flow_user_id: i64,
    flow_session_id: Option<i64>,
    verified_subject: &str,
) -> Result {
    let session_id = current_session(c).map(|session| session.id);
    let Some(user) = concerns::current_user(c)
        .cloned()
        .filter(|user| user.id == flow_user_id)
        .filter(|_| session_id.is_some() && flow_session_id == session_id)
    else {
        let path = if concerns::signed_in(c) {
            reauth_profile(c).await?
        } else {
            "/app/session/new"
        };
        return c.redirect_to_with(
            &c.url_for(path),
            Redirect {
                alert: Some("Google confirmation expired. Try again.".into()),
                ..Default::default()
            },
        );
    };
    if verified_subject.trim().is_empty()
        || linked_subject(c, user.id).await?.as_deref() != Some(verified_subject)
    {
        return google_reauth_alert(
            c,
            "That Google account is not linked here. Confirm with the Google account you sign in with.",
        ).await;
    }
    let now = c.now();
    let session_id = session_id.expect("checked above");
    let issued =
        concerns::session_keys::mark_reauthenticated_for(c.session(), user.id, session_id, now);
    c.app().db.issue_confirmation(
        &issued.token,
        campfire_db::Timestamp::from_jiff(issued.expires_at),
    );
    let context = audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "two_factor.reauthenticate".into(),
                    target: Some(Target::from(&user)),
                    ..Default::default()
                },
                &context,
            )?;
            Ok(())
        })
        .await
        .map_err(Error::internal)?;
    let path = reauth_profile(c).await?;
    c.redirect_to_with(
        &c.url_for(path),
        Redirect {
            notice: Some("Confirmed with Google. Continue with what you were doing.".into()),
            ..Default::default()
        },
    )
}
