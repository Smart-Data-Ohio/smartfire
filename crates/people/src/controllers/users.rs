//! `UsersController` (reference/app/controllers/users_controller.rb): joining with the account's
//! join code, and a user's page.

pub mod avatars;
pub mod banners;
pub mod bans;

pub mod presences;
pub mod profiles;
pub mod push_subscriptions;

pub mod tours;

use campfire_api_types::{
    InviteRefusal, JoinPage, SignInHelpContact, SignInWorkspace, WorkspaceJoin,
};
use campfire_app::account_security;
use campfire_db::models::audit_log::Context;
use campfire_db::models::workspace_invite::{InviteState, WorkspaceInvite};
use campfire_db::{Account, NewUser, User};
use campfire_kit::{
    Ctx, Error, Kit, Param, ParamMap, RateLimit, Result, StatusCode, address_key, halt, permit_keys,
};
use campfire_runtime::active_storage::upload_limit_bytes;
use jiff::SignedDuration;

use super::auth::{self, ResponseMode};
use super::presenters::attachments::{self, Assignment, Record};
use super::presenters::{self};
use crate::app::{App, AppCtx};
use crate::concerns::{self, Before, cast_integer};

// Joining with the join code or a workspace invite is the SPA's (`/app/join/:join_code`,
// `/app/invite/:token`), through its JSON endpoints (`/api/v1/join/:join_code`,
// `/api/v1/invite/:token`). The retained URLs (`/join/:join_code`, `/invite/:token`) go there.

/// `require_unauthenticated_access only: %i[ new create ]`: a signed-in visitor goes home, anyone
/// else to the SPA's join page, which checks the code.
pub async fn new(c: &mut Ctx) -> Result {
    before_actions(c, "users#new", ResponseMode::Html).await?;
    let path = spa_join_path(c, false);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::FOUND)
}

pub async fn new_json(c: &mut Ctx) -> Result {
    let result = join_new(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

/// The retained join form goes, unread, to the SPA's join page: no account is made.
pub async fn create(c: &mut Ctx) -> Result {
    let path = spa_join_path(c, false);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::SEE_OTHER)
}

pub async fn create_json(c: &mut Ctx) -> Result {
    let result = join_create(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

/// As [`new`], for the SPA's invite page.
pub async fn invite_new(c: &mut Ctx) -> Result {
    before_actions(c, "users#new", ResponseMode::Html).await?;
    let path = spa_join_path(c, true);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::FOUND)
}

pub async fn invite_new_json(c: &mut Ctx) -> Result {
    let result = invite_new_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

/// As [`create`]: the invite isn't redeemed.
pub async fn invite_create(c: &mut Ctx) -> Result {
    let path = spa_join_path(c, true);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::SEE_OTHER)
}

/// The SPA's join (`/app/join/:join_code`) or invite (`/app/invite/:token`) page for this
/// request's code or token.
fn spa_join_path(c: &Ctx, invite: bool) -> String {
    let (prefix, key) = if invite {
        ("/app/invite/", "token")
    } else {
        ("/app/join/", "join_code")
    };
    format!(
        "{prefix}{}",
        campfire_routes::escape(c.param_str(key).unwrap_or_default(), false)
    )
}

pub async fn invite_create_json(c: &mut Ctx) -> Result {
    let result = invite_create_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

async fn join_new(c: &mut Ctx, mode: ResponseMode) -> Result {
    before_actions(c, "users#new", mode).await?;
    let account = verify_join_code(c).await?;
    let description = account.settings().description().to_string();
    join_page(c, StatusCode::OK, description, None).await
}

async fn join_create(c: &mut Ctx, mode: ResponseMode) -> Result {
    before_actions(c, "users#create", mode).await?;
    verify_join_code(c).await?;
    create_user(c, None, mode).await
}

async fn invite_new_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    before_actions(c, "users#new", mode).await?;
    verify_invite(c).await?;
    let description = c
        .app()
        .db
        .read(Account::first)
        .await
        .map_err(Error::internal)?
        .map(|account| account.settings().description().to_string())
        .unwrap_or_default();
    join_page(c, StatusCode::OK, description, None).await
}

async fn invite_create_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    before_actions(c, "users#create", mode).await?;
    verify_invite(c).await?;
    create_user(
        c,
        Some(c.param_str("token").unwrap_or_default().to_owned()),
        mode,
    )
    .await
}

/// The retained callbacks, with the JSON body's authenticity token exposed to the forgery check.
async fn before_actions(c: &mut Ctx, endpoint: &'static str, mode: ResponseMode) -> Result<()> {
    auth::before_actions(
        c,
        endpoint,
        Before::default().require_unauthenticated_access(),
        mode,
    )
    .await
}

/// The join or invite page's JSON: the workspace, and why an invite can't be used, if it can't.
async fn join_page(
    c: &mut Ctx,
    status: StatusCode,
    description: String,
    refusal: Option<InviteRefusal>,
) -> Result {
    let (workspace, help_contact) = join_workspace(c, description).await?;
    let page = match refusal {
        None => JoinPage::Join {
            workspace,
            help_contact,
        },
        Some(refusal) => JoinPage::InviteInvalid {
            workspace,
            help_contact,
            refusal,
            reason: refusal_reason(refusal).to_owned(),
        },
    };
    auth::json(c, status, &page)
}

/// The workspace's name, logo and description, and the help contact, as the join page shows them.
async fn join_workspace(
    c: &Ctx,
    description: String,
) -> Result<(SignInWorkspace, Option<SignInHelpContact>)> {
    let (account, help_contact) = c
        .app()
        .db
        .read(|conn| {
            Ok((
                Account::first(conn)?,
                presenters::accounts::help_contact(conn)?,
            ))
        })
        .await
        .map_err(Error::internal)?;
    let mut workspace =
        presenters::workspace_branding::public_for_account(c.app(), account.as_ref()).await?;
    workspace.description = description;
    let help_contact = help_contact.map(|owner| SignInHelpContact {
        name: owner.name,
        email_address: owner.email_address,
    });
    Ok((workspace, help_contact))
}

/// The retained page's status for each refusal: gone, or not found for a token nobody issued.
fn refusal_status(refusal: InviteRefusal) -> StatusCode {
    match refusal {
        InviteRefusal::Unknown => StatusCode::NOT_FOUND,
        _ => StatusCode::GONE,
    }
}

fn refusal_reason(refusal: InviteRefusal) -> &'static str {
    match refusal {
        InviteRefusal::Expired => "It has expired.",
        InviteRefusal::Exhausted => "All its uses have been taken.",
        InviteRefusal::Revoked => "It has been revoked.",
        InviteRefusal::Unknown => "The invite could not be found.",
    }
}

async fn verify_invite(c: &mut Ctx) -> Result<()> {
    let Some(refusal) = invite_refusal(c).await? else {
        return Ok(());
    };
    halt(join_page(c, refusal_status(refusal), String::new(), Some(refusal)).await?)
}

/// Why `params[:token]` can't enroll anyone, if it can't.
async fn invite_refusal(c: &Ctx) -> Result<Option<InviteRefusal>> {
    let token = c.param_str("token").unwrap_or_default().to_owned();
    let invite = c
        .app()
        .db
        .read(move |conn| WorkspaceInvite::find_by_token(conn, &token))
        .await
        .map_err(Error::internal)?;
    Ok(
        match invite.map(|invite| invite.state(campfire_db::Timestamp::from_jiff(c.now()))) {
            Some(InviteState::Active) => None,
            Some(InviteState::Expired) => Some(InviteRefusal::Expired),
            Some(InviteState::Exhausted) => Some(InviteRefusal::Exhausted),
            Some(InviteState::Revoked) => Some(InviteRefusal::Revoked),
            None => Some(InviteRefusal::Unknown),
        },
    )
}

/// The status the retained join or invite page answers for these params, for the SPA shell that
/// draws its counterpart (`/app/join/:join_code`, `/app/invite/:token`).
pub async fn page_status(c: &mut Ctx, invite: bool) -> Result<StatusCode> {
    if invite {
        return Ok(invite_refusal(c)
            .await?
            .map_or(StatusCode::OK, refusal_status));
    }
    Ok(match check_join_code(c).await? {
        JoinCode::Valid(_) => StatusCode::OK,
        JoinCode::Wrong => StatusCode::NOT_FOUND,
        JoinCode::TooMany => StatusCode::TOO_MANY_REQUESTS,
    })
}

async fn create_user(c: &mut Ctx, invite_token: Option<String>, mode: ResponseMode) -> Result {
    if mode == ResponseMode::Json {
        user_params_from_join(c)?;
    }
    let params = user_params(c)?;
    let email_address = params.get("email_address").and_then(|p| p.to_s());
    let attributes = NewUser {
        // users.name is NOT NULL: a missing name fails the insert, as in Rails.
        name: params.get("name").and_then(|p| p.to_s()).ok_or_else(|| {
            Error::internal(anyhow::anyhow!("NOT NULL constraint failed: users.name"))
        })?,
        email_address: email_address.clone(),
        password_digest: concerns::password_digest(
            c,
            params
                .get("password")
                .and_then(|p| p.to_s())
                .filter(|password| !password.is_empty()),
        )
        .await?,
        ..NewUser::default()
    };
    let limit = upload_limit_bytes(c.app()).await? as u64;
    let avatar = Assignment::from_params(&params, "avatar")?
        .stage_with_limit(c.app(), limit)
        .await?;

    // `User.create!(user_params)`
    let result = c
        .app()
        .db
        .write(move |tx| {
            let user = match invite_token {
                Some(token) => WorkspaceInvite::redeem(tx, &token, attributes)?,
                None => Some(User::create(tx, attributes)?),
            };
            let Some(user) = user else { return Ok(None) };
            attachments::assign(tx, Record::user(user.id), "avatar", avatar)?;
            Ok(Some(user))
        })
        .await;
    match result {
        Ok(Some(user)) => {
            concerns::start_new_session_for(c, user).await?;
            let root = c.url_for(&campfire_routes::root());
            mode.signed_in(c, &root)
        }
        Ok(None) => {
            verify_invite(c).await?;
            Err(Error::NotFound)
        }
        // rescue ActiveRecord::RecordNotUnique: `redirect_to new_session_url(email_address: user_params[:email_address])`
        Err(error) if presenters::accounts::is_record_not_unique(&error) => {
            let mut location = c.url_for("/app/session/new");
            if let Some(email_address) = email_address {
                location.push_str(&format!(
                    "?email_address={}",
                    campfire_presentation::helpers::url::cgi_escape(&email_address)
                ));
            }
            mode.navigate(c, &location)
        }
        Err(campfire_db::Error::RecordInvalid(errors)) => mode.invalid(c, &errors),
        Err(error) => Err(Error::internal(error)),
    }
}

/// The JSON endpoints' [`WorkspaceJoin`] fields (multipart parts or a JSON body) and the optional
/// `avatar` part, as the retained form's `user` params. Nothing else the request carries reaches
/// `user_params`.
fn user_params_from_join(c: &mut Ctx) -> Result<()> {
    let text = |key: &str| c.params.get(key).and_then(Param::as_str).map(str::to_owned);
    let (Some(name), Some(email_address), Some(password)) =
        (text("name"), text("emailAddress"), text("password"))
    else {
        return halt(auth::field_error(
            c,
            StatusCode::UNPROCESSABLE_ENTITY,
            "base",
            "The request body isn't valid.",
        )?);
    };
    let join = WorkspaceJoin {
        name,
        email_address,
        password,
    };
    let mut user = ParamMap::new();
    user.insert("name", Param::Str(join.name));
    user.insert("email_address", Param::Str(join.email_address));
    user.insert("password", Param::Str(join.password));
    if let Some(avatar) = c.params.get("avatar").cloned() {
        user.insert("avatar", avatar);
    }
    c.params.insert("user", Param::Hash(user));
    Ok(())
}

/// `User.find(params[key])`: 404 when there's no such user.
pub async fn find_user(c: &Ctx, key: &str) -> Result<User> {
    let id = c
        .param_str(key)
        .and_then(cast_integer)
        .ok_or(Error::NotFound)?;
    c.app()
        .db
        .read(move |conn| User::find_by_id(conn, id))
        .await
        .map_err(Error::internal)?
        .ok_or(Error::NotFound)
}

/// `head :not_found if Current.account.join_code != params[:join_code]`
async fn verify_join_code(c: &mut Ctx) -> Result<Account> {
    match check_join_code(c).await? {
        JoinCode::Valid(account) => Ok(*account),
        JoinCode::Wrong => halt(c.head(StatusCode::NOT_FOUND)),
        JoinCode::TooMany => halt(auth::field_error(
            c,
            StatusCode::TOO_MANY_REQUESTS,
            "base",
            "Too many tries. Wait a few minutes, then open the join link again.",
        )?),
    }
}

pub enum JoinCode {
    Valid(Box<Account>),
    Wrong,
    /// The address has used up its tries, or the workspace its wrong codes: whether the code is
    /// right isn't said.
    TooMany,
}

/// What a wrong join code costs of [`JOIN_CODE_TRIES`], where a right one costs one try. A vanity
/// code is short enough to guess, but a team joining from one office shares an address.
const WRONG_JOIN_CODE_COST: u64 = 10;
/// Per address and [`JOIN_CODE_WINDOW`]: 40 wrong codes, or 400 requests with the right one (a
/// person joining makes three).
const JOIN_CODE_TRIES: u64 = 400;
const JOIN_CODE_WINDOW: SignedDuration = SignedDuration::from_mins(15);
/// Per workspace and [`JOIN_CODE_WINDOW`], from all addresses together: 25 addresses' worth. Past
/// it only the generated code is accepted, which is too long to guess. Its links keep working.
const WRONG_JOIN_CODES: u64 = 1_000;

async fn check_join_code(c: &Ctx) -> Result<JoinCode> {
    try_join_code(c.kit(), c.request.remote_ip()?, c.param_str("join_code")).await
}

/// Checks a join code (or vanity slug) against `Current.account` and counts the try against
/// `address`. Anything that treats a right code differently from a wrong one has to count here.
pub async fn try_join_code(kit: &Kit, address: &str, code: Option<&str>) -> Result<JoinCode> {
    let limit = RateLimit::new("users", JOIN_CODE_TRIES, JOIN_CODE_WINDOW).named("join-code");
    let network = address_key(address);
    let count = || limit.exceeded(kit.rate_limits(), &network, kit.clock().now());
    if count() {
        return Ok(JoinCode::TooMany);
    }
    let account = kit
        .state::<App>()
        .db
        .read(Account::first)
        .await
        .map_err(Error::internal)?
        // `Current.account.join_code` on nil raises NoMethodError.
        .ok_or_else(|| Error::internal(anyhow::anyhow!("undefined method 'join_code' for nil")))?;
    let wrong =
        RateLimit::new("users", WRONG_JOIN_CODES, JOIN_CODE_WINDOW).named("wrong-join-codes");
    if code != Some(account.join_code.as_str())
        && wrong.reached(kit.rate_limits(), "workspace", kit.clock().now())
    {
        return Ok(JoinCode::TooMany);
    }
    if code.is_some_and(|code| account.accepts_join_code(code)) {
        return Ok(JoinCode::Valid(Box::new(account)));
    }
    for _ in 1..WRONG_JOIN_CODE_COST {
        count();
    }
    if wrong.count(kit.rate_limits(), "workspace", kit.clock().now()) == WRONG_JOIN_CODES {
        record_join_codes_limited(kit, account, address).await?;
    }
    Ok(JoinCode::Wrong)
}

/// Tells administrators, in the audit log, that the workspace's limit on wrong join codes was
/// reached, with the address of the last one.
async fn record_join_codes_limited(kit: &Kit, account: Account, address: &str) -> Result<()> {
    tracing::warn!("the workspace's limit on wrong join codes was reached");
    let context = Context {
        ip_address: Some(address.to_string()),
        ..Context::default()
    };
    kit.state::<App>()
        .db
        .write(move |tx| {
            account_security::join_codes_limited(tx, &account, WRONG_JOIN_CODES, &context)
        })
        .await
        .map_err(Error::internal)
}

/// `params.require(:user).permit(:name, :avatar, :email_address, :password)`
fn user_params(c: &Ctx) -> Result<ParamMap> {
    Ok(c.params.require("user")?.permit(&permit_keys(&[
        "name",
        "avatar",
        "email_address",
        "password",
    ])))
}
