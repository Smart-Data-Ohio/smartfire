//! `ApplicationController`'s concerns as before-action functions on [`Ctx`].
//!
//! `ApplicationController` does `include AllowBrowser, Authentication, Authorization,
//! BlockBannedRequests, SetCurrentRequest, SetPlatform, TrackedRoomVisit, VersionHeaders`. Ruby
//! includes a list right to left, so the `included` hooks (and their `before_action`s) run in
//! reverse, and the chain the reference actually runs is (dumped with
//! `reference-tools/campfire/callbacks.rb`):
//!
//! 1. `set_version_headers` (VersionHeaders)
//! 2. `Current.request = request` (SetCurrentRequest)
//! 3. `reject_banned_ip`, unless GET/HEAD (BlockBannedRequests)
//! 4. `require_authentication` (Authentication)
//! 5. `deny_bots` (Authentication)
//! 6. `deny_agent_tokens` (Authentication)
//! 7. `verify_authenticity_token`, unless authenticated by bot key, bot reply token or agent token
//!    (Authentication's `protect_from_forgery with: :exception, unless: -> { ... }`)
//! 8. `allow_browser` (AllowBrowser)
//!
//! then the controller's own before-actions. [`before_actions`] runs 1–8 with a controller's
//! skips ([`Before`]); controllers then call their own (`set_room`, `ensure_can_administer`, ...)
//! in declaration order. Everything returns `Err(Error::Halt(..))` to stop the chain the way a
//! Rails callback that renders or redirects does, so actions just use `?`:
//!
//! ```ignore
//! pub async fn show(c: &mut Ctx) -> Result {
//!     before_actions(c, Before::default()).await?;
//!     let room = set_room(c).await?;          // RoomScoped
//!     ...
//! }
//! ```
//!
//! Our Rails app's `ApplicationController` also includes `SetTimeZone`, `SudoMode` and
//! `TwoFactorEnforcement` (`require_two_factor_enrollment`). Sudo gates and the second-factor
//! controllers and global enrollment enforcement are ported. The session state they keep is in
//! [`session_keys`].
//!
//! Current attributes (`Current.user`, `Current.session`) live in the `Ctx` extensions; read them
//! with [`current_user`] / [`current_session`].

// The frame later controller ports build on; parts are unused until they land.

pub mod agent_api;
mod oauth;
pub mod platform;
pub mod session_keys;
pub mod sudo;
pub mod two_factor;
pub mod user_agent;

#[derive(Clone, Copy)]
pub struct CurrentAgent {
    pub agent_id: i64,
    pub credential_id: i64,
    pub oauth: bool,
    pub paused: bool,
}

use campfire_db::models::agent_access;
use campfire_db::{
    Ban, Membership, NewSession, PasswordDigest, PushSubscription, Room, Session, User,
};
use campfire_kit::{Cookie, Ctx, Error, Result, SameSite, StatusCode, halt};

use crate::app::AppCtx;
use crate::authentication::SignInProof;
pub use crate::ruby::ruby_to_i;

/// The route that matched the current request (`request.path_parameters` plus the endpoint),
/// available to actions as `c.current::<MatchedRoute>()`.
#[derive(Debug, Clone)]
pub struct MatchedRoute {
    pub endpoint: &'static str,
}

// --- Current -----------------------------------------------------------------------------------

/// `Current.user`
#[derive(Debug, Clone)]
pub struct CurrentUser(pub User);

/// `Current.session`
#[derive(Debug, Clone)]
pub struct CurrentSession(pub Session);

/// `authenticated_by` (`"".inquiry`, `"session"`, `"bot_key"`, `"bot_reply"` or `"agent_token"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthenticatedBy {
    #[default]
    Nothing,
    Session,
    BotKey,
    BotReply,
    AgentToken,
}

impl AuthenticatedBy {
    /// The key-authenticated callers `protect_from_forgery` leaves alone: they send no cookies, so
    /// there's no session to forge.
    pub fn skips_forgery_protection(self) -> bool {
        matches!(self, Self::BotKey | Self::BotReply | Self::AgentToken)
    }
}

pub fn current_user(c: &Ctx) -> Option<&User> {
    c.current::<CurrentUser>().map(|current| &current.0)
}

/// `Current.user` where a before-action guarantees one (after `require_authentication`).
pub fn require_current_user(c: &Ctx) -> Result<&User> {
    current_user(c).ok_or_else(|| Error::internal(anyhow::anyhow!("no Current.user")))
}

pub fn current_session(c: &Ctx) -> Option<&Session> {
    c.current::<CurrentSession>().map(|current| &current.0)
}

/// The endpoint of the calling browser's own push subscription, which a request that signs other
/// devices out names so that this browser keeps its notifications.
pub fn current_push_endpoint(c: &Ctx) -> Option<String> {
    c.param_str("push_subscription_endpoint")
        .map(str::to_string)
}

/// `signed_in?`
pub fn signed_in(c: &Ctx) -> bool {
    current_user(c).is_some()
}

pub fn authenticated_by(c: &Ctx) -> AuthenticatedBy {
    c.current::<AuthenticatedBy>().copied().unwrap_or_default()
}

fn set_authenticated_by(c: &mut Ctx, by: AuthenticatedBy) {
    c.set_current(by);
}

// --- The ApplicationController chain ---------------------------------------------------------

/// How a controller's `allow_unauthenticated_access` / `require_unauthenticated_access` /
/// `allow_bot_access` / `allow_agent_access` / `skip_forgery_protection` change the chain for one
/// action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Before {
    pub authentication: Authentication,
    /// `deny_bots` (skipped by `allow_bot_access`).
    pub deny_bots: bool,
    /// `deny_agent_tokens` (skipped by `allow_agent_access`).
    pub deny_agent_tokens: bool,
    /// `verify_authenticity_token` (skipped by `skip_forgery_protection`).
    pub forgery_protection: bool,
    /// `allow_browser` (skipped by `skip_allow_browser`).
    pub allow_browser: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authentication {
    /// `require_authentication`
    Required,
    /// MembersController overrides request_authentication with an empty JSON 401.
    JsonUnauthorized,
    /// `allow_unauthenticated_access`: skip `require_authentication`.
    Skipped,
    /// `require_unauthenticated_access`: skip `require_authentication`, then (after the rest of
    /// the chain, as it's declared in the subclass) `restore_authentication` and
    /// `redirect_signed_in_user_to_root`.
    RequireUnauthenticated,
}

impl Default for Before {
    fn default() -> Self {
        Self {
            authentication: Authentication::Required,
            deny_bots: true,
            deny_agent_tokens: true,
            forgery_protection: true,
            allow_browser: true,
        }
    }
}

impl Before {
    pub fn allow_unauthenticated_access(self) -> Self {
        Self {
            authentication: Authentication::Skipped,
            ..self
        }
    }

    pub fn require_unauthenticated_access(self) -> Self {
        Self {
            authentication: Authentication::RequireUnauthenticated,
            ..self
        }
    }

    pub fn allow_bot_access(self) -> Self {
        Self {
            deny_bots: false,
            ..self
        }
    }

    #[allow(dead_code)] // for the agent API controllers
    pub fn allow_agent_access(self) -> Self {
        Self {
            deny_agent_tokens: false,
            ..self
        }
    }

    pub fn skip_forgery_protection(self) -> Self {
        Self {
            forgery_protection: false,
            ..self
        }
    }

    /// For images a page links: the incompatible-browser page in their place is never shown.
    pub fn skip_allow_browser(self) -> Self {
        Self {
            allow_browser: false,
            ..self
        }
    }
}

/// `ApplicationController`'s before-actions, in the order the reference runs them.
pub async fn before_actions(c: &mut Ctx, before: Before) -> Result<()> {
    before_actions_with_authentication(c, before, None, None).await
}

/// Subclass overrides of `request_authentication` and `deny_bots`, preserving their
/// positions in the callback chain (including authentication before CSRF).
pub async fn before_actions_with_authentication(
    c: &mut Ctx,
    before: Before,
    request_authentication_override: Option<fn(&mut Ctx) -> Result<()>>,
    deny_bots_override: Option<fn(&mut Ctx) -> Result<()>>,
) -> Result<()> {
    set_version_headers(c);
    set_current_request(c);
    reject_banned_ip(c).await?;
    if before.authentication == Authentication::Required {
        if let Some(request_authentication) = request_authentication_override {
            if !(restore_authentication(c).await?
                || bot_authentication(c).await?
                || agent_authentication(c).await?)
            {
                request_authentication(c)?;
            }
        } else {
            require_authentication(c).await?;
        }
    }
    if before.authentication == Authentication::JsonUnauthorized
        && !(restore_authentication(c).await?
            || bot_authentication(c).await?
            || agent_authentication(c).await?)
    {
        if c.format()?.is_some_and(|format| format.is("json")) {
            return halt(head(StatusCode::UNAUTHORIZED));
        }
        request_authentication(c).await?;
    }
    if before.deny_bots {
        deny_bots_override.unwrap_or(deny_bots)(c)?;
    }
    if before.deny_agent_tokens {
        deny_agent_tokens(c)?;
    }
    if c.request.path() != "/agents/mcp" && agent_api::action_paused(c).await? {
        return halt(c.render(
            StatusCode::FORBIDDEN,
            &campfire_kit::format::JSON,
            serde_json::json!({"error":"agent_paused"}).to_string(),
        ));
    }
    let forgery_protection = before.forgery_protection;
    if forgery_protection && !authenticated_by(c).skips_forgery_protection() {
        c.verify_authenticity_token()?;
    }
    if before.allow_browser {
        allow_browser(c).await?;
    }
    enforce_two_factor_for_restored_session(c).await?;
    if before.authentication == Authentication::RequireUnauthenticated {
        restore_authentication(c).await?;
        redirect_signed_in_user_to_root(c)?;
    }
    redirect_to_spa(c).await?;
    Ok(())
}

// --- The new UI ----------------------------------------------------------------------------------

/// All signed-in people use the SPA, including those with an old stored UI preference.
pub async fn next_ui(_c: &Ctx, _user: &User) -> Result<bool> {
    Ok(true)
}

/// A signed-in person who opens a classic page the SPA has (`campfire_spa::screens`) goes to that
/// page's SPA URL, with a 302: the old URLs (bookmarks, push and mail links) are aliases. Only for
/// a signed-in person's `GET` or `HEAD` that navigates to an HTML page ([`navigates`]): not a
/// script's, a JSON request or a bare `fetch()`. A `classic` query parameter is
/// dropped, not obeyed. A notice or alert left for the page is kept for the SPA, whose shell shows
/// it. It runs last in the chain, so signing in, two-step enforcement and the rest come first, and
/// a page's own checks (room access) are the SPA's to make.
pub async fn redirect_to_spa(c: &mut Ctx) -> Result<()> {
    use campfire_kit::format;

    if !(c.request.is_get() || c.request.is_head()) {
        return Ok(());
    }
    if authenticated_by(c) != AuthenticatedBy::Session || c.request.is_xhr() {
        return Ok(());
    }
    let location = alias_location(c).await?;
    let Some(location) = location else {
        return Ok(());
    };
    if !matches!(c.format()?, Some(f) if f == &format::HTML || f == &format::ALL) || !navigates(c) {
        return Ok(());
    }
    keep_waiting_flash(c);
    halt(crate::navigation::redirect_alias(c, &location)?)
}

/// Resolve a durable alias, retaining only room-query records the viewer may open.
pub async fn alias_location(c: &Ctx) -> Result<Option<String>> {
    let Some(endpoint) = c.current::<MatchedRoute>().map(|route| route.endpoint) else {
        return Ok(None);
    };
    let query = Some(c.request.query_string()).filter(|query| !query.is_empty());
    let path = crate::navigation::normalize_path(c.request.path());
    let screen_path = screen_path(&path);
    let location = if endpoint == "rooms#show" {
        let confirmed = confirmed_room_query(c, screen_path, query).await?;
        campfire_spa::screens::spa_url_confirmed(endpoint, screen_path, query, confirmed)
    } else {
        campfire_spa::screens::profile_url(
            endpoint,
            screen_path,
            query,
            require_current_user(c)?.id,
        )
    };
    Ok(location)
}

/// Drop the recognized HTML suffixes from the normalized route path for the screen map.
fn screen_path(path: &str) -> &str {
    path.strip_suffix(".html")
        .or_else(|| path.strip_suffix(".xhtml"))
        .unwrap_or(path)
}

/// A notice or alert a classic action left for this page (`redirect_to ..., notice:`) carries on
/// to the SPA page this request is sent to, whose shell shows it.
pub fn keep_waiting_flash(c: &mut Ctx) {
    if !c.peek_flash().is_empty() {
        c.flash().keep(None);
    }
}

/// A retained authentication or public page's URL (bookmarks, mail links, old tabs, a form
/// posted from a page loaded before the cutover) goes to the SPA page at `path`, with this
/// request's query string as it came and its waiting notice or alert kept for that page. A `GET`
/// or `HEAD` gets `status` (302, or 301 for a page that has moved for good); any other method a
/// 303, so the browser follows with a `GET`. Callers send a form here before acting on it: nothing
/// is signed in, consumed or changed. A request that wants JSON is the caller's to answer first.
pub fn redirect_to_signed_out_spa(c: &mut Ctx, path: &str, status: StatusCode) -> Result {
    let status = if c.request.is_get() || c.request.is_head() {
        status
    } else {
        StatusCode::SEE_OTHER
    };
    let query = c.request.query_string();
    let location = match query {
        "" => path.to_owned(),
        query if path.contains('?') => format!("{path}&{query}"),
        query => format!("{path}?{query}"),
    };
    keep_waiting_flash(c);
    let location = c.url_for(&location);
    c.redirect_to_with(
        &location,
        campfire_kit::Redirect {
            status: Some(status),
            ..Default::default()
        },
    )
}

/// Whether this request is a page navigation: it asks for HTML (a Turbo Stream's types include
/// it) and isn't a JSON request. A request whose format can't be read counts as neither.
pub fn html_navigation(c: &mut Ctx) -> bool {
    !sudo::json_request(c).unwrap_or(true)
        && c.format()
            .ok()
            .flatten()
            .is_some_and(|f| f.symbol == "html" || f.string.contains("html"))
}

/// Where a gate sends this request: a page navigation to the SPA's page `spa`, anything else to
/// the retained route `retained` it replaced, which still answers a JSON or other non-HTML request
/// in its own format (a 401, a 406) rather than with the SPA's HTML. The SPA's JSON API is the
/// exception: it never hands the redirect on, but answers with where to navigate (or a typed
/// error), so it names the SPA's page for the page load that follows.
pub fn auth_page_url(c: &mut Ctx, spa: &str, retained: &str) -> String {
    let navigates = html_navigation(c) || c.request.path().starts_with("/api/v1/");
    let path = if navigates { spa } else { retained };
    c.url_for(path)
}

/// The navigation gates for the SPA, before checking a person's session. A waiting flash is kept
/// for the next hop.
pub fn coexistence_navigation(c: &mut Ctx) -> Result<bool> {
    use campfire_kit::format;

    if !(c.request.is_get() || c.request.is_head()) {
        return Ok(false);
    }
    if c.request.is_xhr() {
        return Ok(false);
    }
    if !matches!(c.format()?, Some(kind) if kind == &format::HTML || kind == &format::ALL)
        || !navigates(c)
    {
        return Ok(false);
    }
    keep_waiting_flash(c);
    Ok(true)
}

/// `thread` and `message_id` the viewer can open in the room `path` names. Anything else (another
/// room, a room they aren't in, a deleted row) is left off, so the redirect stays on the plain
/// room route.
pub(crate) async fn confirmed_room_query(
    c: &Ctx,
    path: &str,
    query: Option<&str>,
) -> Result<campfire_spa::screens::ConfirmedRoomQuery> {
    let none = campfire_spa::screens::ConfirmedRoomQuery {
        thread: None,
        message: None,
    };
    let Some(room_id) = campfire_spa::screens::room_show_id(path) else {
        return Ok(none);
    };
    let ids = campfire_spa::screens::room_query_ids(query);
    if ids.thread.is_none() && ids.message.is_none() {
        return Ok(none);
    }
    let Some(user_id) = current_user(c).map(|user| user.id) else {
        return Ok(none);
    };
    let thread_id = ids.thread.map(|id| id as i64);
    let message_id = ids.message.map(|id| id as i64);
    c.app()
        .db
        .read(move |conn| {
            if Room::find_for_user(conn, user_id, room_id)?.is_none() {
                return Ok(none);
            }
            let thread = match thread_id {
                Some(id) => match campfire_db::ChannelThread::find_by_id(conn, id)? {
                    Some(thread)
                        if thread.room_id == room_id && thread.readable_by(conn, user_id)? =>
                    {
                        Some(thread.id as u64)
                    }
                    _ => None,
                },
                None => None,
            };
            let message = match message_id {
                Some(id) => match campfire_db::Message::find_reachable(conn, user_id, id) {
                    Ok(message) => Some(message),
                    Err(campfire_db::Error::RecordNotFound(_)) => None,
                    Err(error) => return Err(error),
                }
                .and_then(|message| {
                    if message.room_id != room_id {
                        return None;
                    }
                    let on_thread =
                        thread.is_some_and(|thread| message.thread_id == Some(thread as i64));
                    let on_timeline = thread.is_none() && message.thread_id.is_none();
                    (on_thread || on_timeline).then_some(message.id as u64)
                }),
                None => None,
            };
            Ok(campfire_spa::screens::ConfirmedRoomQuery { thread, message })
        })
        .await
        .map_err(Error::internal)
}

/// A browser opening a page: `Sec-Fetch-Mode: navigate` outside a frame, or, from a client that
/// sends no Fetch Metadata, an `Accept` naming `text/html`. A `fetch()` or `curl` with the session
/// cookie and `Accept: */*`, or a script's `fetch()` of HTML (`Sec-Fetch-Mode: cors`), isn't one,
/// so it isn't redirected.
fn navigates(c: &Ctx) -> bool {
    // A browser that sends Fetch Metadata says what the request is: only a top-level navigation
    // counts, whatever it accepts (a script's `fetch()` or a frame's load doesn't). The SPA's
    // service worker forwards a navigation with `Sec-Fetch-Dest: empty`, so any destination but a
    // nested browsing context's counts.
    if let Some(mode) = c.request.header("sec-fetch-mode") {
        let nested = c.request.header("sec-fetch-dest").is_some_and(|dest| {
            ["iframe", "frame", "fencedframe", "embed", "object"]
                .iter()
                .any(|nested| dest.eq_ignore_ascii_case(nested))
        });
        return mode.eq_ignore_ascii_case("navigate") && !nested;
    }
    c.request
        .header("accept")
        .is_some_and(|accept| accept.to_ascii_lowercase().contains("text/html"))
}

// --- VersionHeaders ----------------------------------------------------------------------------

/// `set_version_headers`: `X-Version` and `X-Rev` (`config/initializers/version.rb`).
pub fn set_version_headers(c: &mut Ctx) {
    let config = &c.app().config;
    let (version, revision) = (config.app_version.clone(), config.git_revision.clone());
    c.set_header("x-version", &version);
    // Rails drops a header set to nil.
    if let Some(revision) = revision {
        c.set_header("x-rev", &revision);
    }
}

// --- SetCurrentRequest -------------------------------------------------------------------------

/// `Current.request = request`. `default_url_options` then carry the request's host and
/// protocol, which is what `Ctx::url_for` already does, so there's nothing to store.
pub fn set_current_request(_c: &mut Ctx) {}

// --- BlockBannedRequests -----------------------------------------------------------------------

/// `reject_banned_ip`, unless the request is safe (GET/HEAD): 429 for a banned `remote_ip`.
pub async fn reject_banned_ip(c: &mut Ctx) -> Result<()> {
    if c.request.is_get() || c.request.is_head() {
        return Ok(());
    }
    reject_banned_ip_always(c).await
}

/// [`reject_banned_ip`] on every method, for a GET that checks a secret in its URL.
pub async fn reject_banned_ip_always(c: &mut Ctx) -> Result<()> {
    let ip = c.request.remote_ip()?.to_string();
    let banned = c
        .app()
        .db
        .read(move |conn| Ban::banned(conn, &ip))
        .await
        .map_err(Error::internal)?;
    if banned {
        return halt(head(StatusCode::TOO_MANY_REQUESTS));
    }
    Ok(())
}

// --- Authentication ----------------------------------------------------------------------------

/// `Authentication::SessionLookup#find_session_by_cookie`
pub async fn find_session_by_cookie(c: &Ctx) -> Result<Option<Session>> {
    let Some(token) = c.cookies.signed("session_token") else {
        return Ok(None);
    };
    c.app()
        .db
        .read(move |conn| Session::find_by_token(conn, &token))
        .await
        .map_err(Error::internal)
}

/// `require_authentication`: `restore_authentication || bot_authentication ||
/// agent_authentication || request_authentication`.
pub async fn require_authentication(c: &mut Ctx) -> Result<()> {
    if restore_authentication(c).await?
        || bot_authentication(c).await?
        || agent_authentication(c).await?
    {
        return Ok(());
    }
    request_authentication(c).await
}

/// `restore_authentication`: resume the session named by the `session_token` cookie, unless it
/// has expired ([`session_expired`]), in which case it's destroyed and its cookie dropped.
pub async fn restore_authentication(c: &mut Ctx) -> Result<bool> {
    let Some(token) = c.cookies.signed("session_token") else {
        return Ok(false);
    };
    let now = c.now();
    let preload_layout = matches!(
        c.request.method,
        campfire_kit::Method::GET | campfire_kit::Method::HEAD
    ) && (c.request.path().starts_with("/agents")
        || c.request.path().starts_with("/account/bots")
        || c.request.path().starts_with("/users/"));
    let found = c
        .app()
        .db
        .read(move |conn| {
            let Some(session) = Session::find_by_token(conn, &token)? else {
                return Ok(None);
            };
            let user = User::find_by_id_with(conn, session.user_id, |row| {
                if preload_layout {
                    crate::controllers::presenters::layout_preferences::LoadedPreferences::from_row(
                        row, now,
                    )
                    .map(Some)
                } else {
                    Ok(None)
                }
            })?;
            Ok(Some((session, user)))
        })
        .await
        .map_err(Error::internal)?;
    let Some((session, user)) = found else {
        return Ok(false);
    };
    let (user, preferences) = match user {
        Some((user, preferences)) => (Some(user), preferences),
        None => (None, None),
    };
    let now = campfire_db::Timestamp::from_jiff(c.now());
    if user.as_ref().is_some_and(|user| {
        session_expired(
            &session,
            user,
            c.app().config.admin_session_idle_timeout,
            now,
        )
    }) {
        c.app()
            .db
            .write(move |tx| session.destroy(tx))
            .await
            .map_err(Error::internal)?;
        c.cookies.delete("session_token");
        return Ok(false);
    }
    if let Some(preferences) = preferences {
        c.set_current(preferences);
    }
    resume_session(c, session, user).await?;
    enforce_two_factor_for_restored_session(c).await?;
    Ok(true)
}

/// `Session#expired?`: administrators' sessions end after `ADMIN_SESSION_IDLE_TIMEOUT_DAYS`
/// without activity (`config/initializers/session_lifetimes.rb`); members' never do. Checked when
/// a request restores the session and when a cable connects.
pub fn session_expired(
    session: &Session,
    user: &User,
    idle_timeout: jiff::SignedDuration,
    now: campfire_db::Timestamp,
) -> bool {
    user.is_administrator() && session.last_active_at < now.ago(idle_timeout)
}

/// What a presence heartbeat does first (`WorkspacePresenceChannel#heartbeat`): end the session
/// if it has idled past [`session_expired`]. A session that's already gone is left alone.
pub fn expire_idle_timed_out_session(
    tx: &mut campfire_db::Tx<'_>,
    session_id: i64,
    timeout: jiff::SignedDuration,
) -> campfire_db::Result<()> {
    let fresh = match Session::find(tx.conn(), session_id) {
        Ok(session) => session,
        Err(campfire_db::Error::RecordNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    let user = User::find(tx.conn(), fresh.user_id)?;
    if session_expired(&fresh, &user, timeout, tx.now()) {
        fresh.destroy(tx)?;
    }
    Ok(())
}

/// `TwoFactorEnforcement#require_two_factor_enrollment`. The callback and every late restore
/// share this gate. Verified sessions do not query the credential; key authentication is exempt.
pub async fn enforce_two_factor_for_restored_session(c: &mut Ctx) -> Result<()> {
    let setup_page = setup_page(c);
    let Some(session) = current_session(c) else {
        return Ok(());
    };
    let Some(user) = current_user(c) else {
        return Ok(());
    };
    if authenticated_by(c) != AuthenticatedBy::Session || !user.requires_two_factor() {
        return Ok(());
    }
    // Use the trusted dispatcher endpoint, never query/body controller or action parameters.
    let endpoint = c.current::<MatchedRoute>().map(|r| r.endpoint);
    if endpoint.is_some_and(|endpoint| {
        let (controller, action) = endpoint.split_once('#').unwrap_or((endpoint, ""));
        matches!(controller, "two_factor/challenges" | "pwa")
            || (controller == "two_factor/setups" && matches!(action, "show" | "create"))
            || (controller == "sessions" && action == "destroy")
    }) || setup_page
        || session.two_factor_verified()
    {
        return Ok(());
    }
    let user = user.clone();
    let enabled = c
        .app()
        .db
        .read(move |conn| user.two_factor_enabled(conn))
        .await
        .map_err(Error::internal)?;
    let json = sudo::json_request(c)?;
    let html = html_navigation(c);
    if enabled {
        terminate_current_session(c).await?;
        if html {
            return halt(c.redirect_to_with(
                &c.url_for("/app/session/new"),
                campfire_kit::Redirect {
                    alert: Some("Sign in again to verify two-step sign-in.".into()),
                    ..Default::default()
                },
            )?);
        }
        halt(head(StatusCode::UNAUTHORIZED))
    } else if json {
        c.no_store();
        halt(c.json(
            StatusCode::FORBIDDEN,
            &campfire_api_types::ApiErrorResponse {
                error: campfire_api_types::ApiError::TwoFactorRequired {
                    message: "Set up two-step sign-in to continue".into(),
                    requirement: campfire_api_types::TwoFactorRequirement::Setup {
                        location: c.url_for(TWO_FACTOR_SETUP_PAGE),
                    },
                },
            },
        )?)
    } else if html {
        if c.request.is_get() {
            let url = authentication_return_url(c);
            c.session().insert(session_keys::RETURN_TO_KEY, url);
        }
        halt(c.redirect_to(&c.url_for(&format!("{TWO_FACTOR_SETUP_PAGE}?required=true")))?)
    } else {
        halt(head(StatusCode::FORBIDDEN))
    }
}

/// The SPA's two-step setup screen, where the enrollment gate sends a session that must set up
/// two-step sign-in.
const TWO_FACTOR_SETUP_PAGE: &str = "/app/two_factor/setup";

/// Loading the setup screen as a page is never gated on setting up, whichever route serves it, so
/// the gate's redirect can't send it back to itself. Any other request for it (JSON, say) stays
/// behind the gate and gets its answer.
fn setup_page(c: &mut Ctx) -> bool {
    (c.request.is_get() || c.request.is_head())
        && c.request.path() == TWO_FACTOR_SETUP_PAGE
        && html_navigation(c)
}

/// `bot_authentication`: `params[:bot_key].present?` and a matching active bot.
pub async fn bot_authentication(c: &mut Ctx) -> Result<bool> {
    let Some(param) = c.params.get("bot_key").filter(|p| p.is_present()) else {
        return Ok(false);
    };
    // `params[:bot_key].strip` raises NoMethodError for a hash or array.
    let Some(bot_key) = param.as_str().map(|key| ruby_strip(key).to_string()) else {
        return Err(Error::internal(anyhow::anyhow!(
            "undefined method 'strip' for bot_key"
        )));
    };
    // `params[:room_id]` for `authenticate_bot_reply_token`, compared `to_s`: nil is "", and a
    // hash or array never matches a signed room id.
    let room_id = match c.params.get("room_id") {
        None => Some(String::new()),
        Some(param) => param.as_str().map(str::to_string),
    };
    let (secrets, now) = (c.app().secrets.clone(), c.now());
    let bot = c
        .app()
        .db
        .read(move |conn| {
            if let Some(bot) = User::authenticate_bot(conn, &bot_key)? {
                return Ok(Some((bot, AuthenticatedBy::BotKey)));
            }
            let Some(room_id) = room_id else {
                return Ok(None);
            };
            Ok(
                authenticate_bot_reply_token(conn, &secrets, &bot_key, &room_id, now)?
                    .map(|bot| (bot, AuthenticatedBy::BotReply)),
            )
        })
        .await
        .map_err(Error::internal)?;
    match bot {
        Some((bot, by)) => {
            c.set_current(CurrentUser(bot));
            set_authenticated_by(c, by);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// `User.authenticate_bot_reply_token(token, room_id:)`: a webhook reply token that verifies for
/// this room (`rails_compat::verifiers::bot_reply`), naming an active bot (`active_bots.find_by(id:)`)
/// that is still a member of the room (`bot.rooms.exists?(room_id)`).
pub fn authenticate_bot_reply_token(
    conn: &campfire_db::Connection,
    secrets: &rails_compat::Secrets,
    token: &str,
    room_id: &str,
    now: jiff::Timestamp,
) -> campfire_db::Result<Option<User>> {
    let Some(bot_id) = rails_compat::verifiers::bot_reply::verify(secrets, token, room_id, now)
    else {
        return Ok(None);
    };
    // Active Record casts the id: an integer, or a string of digits.
    let bot_id = bot_id
        .as_i64()
        .or_else(|| bot_id.as_str().and_then(|id| id.trim().parse().ok()));
    let (Some(bot_id), Ok(room_id)) = (bot_id, room_id.parse::<i64>()) else {
        return Ok(None);
    };
    let bot = match User::find_active_bot(conn, bot_id) {
        Ok(bot) => bot,
        Err(campfire_db::Error::RecordNotFound(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if campfire_db::models::agent_access::is_personal_user(conn, bot.id)? {
        return Ok(None);
    }
    Ok(Membership::find_by_room_and_user(conn, room_id, bot.id)?.map(|_| bot))
}

/// Bearer authentication uses the persisted credential and the agent's current active state.
/// Unknown, revoked, expired and suspended credentials halt with 401; endpoint policy then
/// denies a valid agent token on every controller that hasn't opted into agent access.
pub async fn agent_authentication(c: &mut Ctx) -> Result<bool> {
    let Some(secret) = agent_bearer_secret(c.request.header("authorization")).map(str::to_string)
    else {
        return Ok(false);
    };
    let ip = c.request.remote_ip()?.to_string();
    let db = &c.app().db;
    let now = db.env().now();
    let origin = db.env().default_url_origin.clone();
    let identity = db
        .read_snapshot(move |conn| agent_access::verify_identity(conn, &secret, now, &origin))
        .await
        .map_err(Error::internal)?;
    let Some(identity) = identity else {
        return halt(head(StatusCode::UNAUTHORIZED));
    };
    if identity.oauth && c.request.path() != "/agents/mcp" {
        return halt(head(StatusCode::UNAUTHORIZED));
    }
    let presence = c.app().agent_presence.clone();
    // Only a credential that works needs the writer, which records its use.
    let identity = db
        .write(move |tx| {
            agent_access::record_identity_use(tx, &identity, &ip)?;
            presence.seen(tx.conn(), identity.agent_id, now)?;
            Ok(identity)
        })
        .await
        .map_err(Error::internal)?;
    c.set_current(CurrentAgent {
        agent_id: identity.agent_id,
        credential_id: identity.credential_id,
        oauth: identity.oauth,
        paused: identity.paused,
    });
    c.set_current(CurrentUser(identity.user));
    set_authenticated_by(c, AuthenticatedBy::AgentToken);
    Ok(true)
}

/// AgentAuthorization: membership is checked by each controller first, with 404. Missing
/// capabilities return the same JSON 403 for bot keys, agent tokens and bot sessions.
pub async fn ensure_agent_capability(
    c: &mut Ctx,
    capability: &'static str,
    room_id: i64,
) -> Result<()> {
    let user = require_current_user(c)?;
    if !user.is_bot()
        && !matches!(
            authenticated_by(c),
            AuthenticatedBy::BotKey | AuthenticatedBy::AgentToken
        )
    {
        return Ok(());
    }
    let user_id = user.id;
    let allowed = c
        .app()
        .db
        .read(move |conn| {
            campfire_db::models::agent_access::capability_for_user(
                conn, user_id, capability, room_id,
            )
        })
        .await
        .map_err(Error::internal)?;
    if allowed == Some(false) {
        let body =
            serde_json::json!({"error":format!("Forbidden: agent lacks {capability} capability")})
                .to_string();
        return halt(c.render(StatusCode::FORBIDDEN, &campfire_kit::format::JSON, body));
    }
    Ok(())
}

/// `agent_bearer_secret`: `scheme, token = request.authorization.to_s.split(" ", 2)`, then the
/// token (stripped) if the scheme is `Bearer` in any case.
pub fn agent_bearer_secret(authorization: Option<&str>) -> Option<&str> {
    // `split(" ", 2)` is awk-style: leading whitespace skipped, then one run of it separates.
    let authorization = authorization?.trim_start_matches(ruby_space);
    let (scheme, token) = authorization.split_once(ruby_space)?;
    let token = token.trim_start_matches(ruby_space);
    if !scheme.eq_ignore_ascii_case("Bearer") || token.chars().all(char::is_whitespace) {
        return None;
    }
    Some(ruby_strip(token)).filter(|token| !token.is_empty())
}

/// The whitespace Ruby's awk-style `split(" ")` splits on.
fn ruby_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
}

/// A validated replay URL supplied by a protocol endpoint instead of its raw query string.
#[derive(Clone)]
pub struct AuthenticationReturnUrl(pub String);

fn authentication_return_url(c: &mut Ctx) -> String {
    c.take_current::<AuthenticationReturnUrl>()
        .map_or_else(|| c.request.url(), |url| url.0)
}

/// `request_authentication`: someone waiting on their second factor goes back to the challenge;
/// anyone else to sign in, remembering the page they were after. A page navigation goes to the
/// SPA's pages; any other request to the retained routes, which answer it as before (a JSON
/// request to sign in gets a 401, not the SPA's HTML).
pub async fn request_authentication(c: &mut Ctx) -> Result<()> {
    if two_factor_pending_user(c).await?.is_some() {
        let location = auth_page_url(c, "/app/two_factor/challenge", "/two_factor_challenge");
        return halt(c.redirect_to(&location)?);
    }
    // Only page navigations bounce back after sign in: not background polls (JSON) or form
    // submissions.
    if bounce_back_after_sign_in(c)? {
        let url = authentication_return_url(c);
        c.session().insert(session_keys::RETURN_TO_KEY, url);
    }
    let location = auth_page_url(c, "/app/session/new", &campfire_routes::new_session());
    halt(c.redirect_to(&location)?)
}

/// `bounce_back_after_sign_in?`: `request.get? && request.format.html?`.
fn bounce_back_after_sign_in(c: &mut Ctx) -> Result<bool> {
    if !c.request.is_get() {
        return Ok(false);
    }
    let format = c.format()?;
    Ok(format.is_some_and(|format| format.symbol == "html" || format.string.contains("html")))
}

/// `two_factor_pending_user`: the active user a still-valid pending second factor names. A pending
/// password sign-in needs the checked password and any matched secondary address to stay valid,
/// and a sign-in link must still be good.
pub async fn two_factor_pending_user(c: &mut Ctx) -> Result<Option<User>> {
    let now = c.now();
    let Some(user_id) = session_keys::two_factor_pending_user_id(c.session(), now) else {
        return Ok(None);
    };
    let session = c.session();
    let needs_proof = SignInProof::required_for(&session_keys::two_factor_pending_method(session));
    let proof = session_keys::two_factor_pending_proof(session);
    let db_now = c.app().db.env().now();
    let secrets = c.app().secrets.clone();
    c.app()
        .db
        .read(move |conn| {
            let user = match User::find_active(conn, user_id) {
                Ok(user) => user,
                Err(campfire_db::Error::RecordNotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            if needs_proof {
                let Some(proof) = proof else {
                    return Ok(None);
                };
                if !proof.still_valid(conn, &secrets, &user, db_now)? {
                    return Ok(None);
                }
            }
            Ok(Some(user))
        })
        .await
        .map_err(Error::internal)
}

/// `redirect_signed_in_user_to_root`
pub fn redirect_signed_in_user_to_root(c: &mut Ctx) -> Result<()> {
    if signed_in(c) {
        let root = c.url_for(&campfire_routes::root());
        return halt(c.redirect_to(&root)?);
    }
    Ok(())
}

/// `has_secure_password`'s `password=`, hashed on the blocking pool ahead of the write that saves
/// it, so bcrypt (about 250 ms) holds neither an async thread nor the database writer.
pub async fn password_digest(c: &Ctx, password: Option<String>) -> Result<Option<PasswordDigest>> {
    let Some(password) = password else {
        return Ok(None);
    };
    PasswordDigest::hash(password, c.app().db.env().bcrypt_cost)
        .await
        .map(Some)
        .map_err(Error::internal)
}

/// `User.active.authenticate_by(email_address:, password:)`: the user is looked up on a reader,
/// and the password checked once the reader is released.
pub async fn authenticate_by(
    c: &Ctx,
    email_address: String,
    password: String,
) -> Result<Option<(User, SignInProof)>> {
    // `authenticate_by` returns nil for a blank password before looking anything up.
    if password.is_empty() {
        return Ok(None);
    }
    let candidate = c
        .app()
        .db
        .read_snapshot(move |conn| User::find_active_by_sign_in_address(conn, &email_address))
        .await
        .map_err(Error::internal)?;
    let secondary_id = candidate.as_ref().and_then(|matched| matched.secondary_id);
    let user = tokio::task::spawn_blocking(move || {
        User::authenticated(candidate.map(|matched| matched.user), &password)
    })
    .await
    .map_err(Error::internal)?;
    Ok(user.map(|user| {
        let proof = SignInProof::new(&c.app().secrets, &user, secondary_id);
        (user, proof)
    }))
}

pub enum SessionStart {
    Started(Box<Session>),
    SignInInvalid,
    ChallengeRequired,
}

/// `start_new_session_for(user)`: a new session created after first-run or registration.
pub async fn start_new_session_for(c: &mut Ctx, user: User) -> Result<Session> {
    let SessionStart::Started(session) = start_session(c, user, false, None, None, true).await?
    else {
        unreachable!("registration has no sign-in proof");
    };
    Ok(*session)
}

/// A verified session for fixture sign-ins.
#[cfg(feature = "test-support")]
pub async fn start_new_verified_session_for(c: &mut Ctx, user: User) -> Result<Session> {
    let SessionStart::Started(session) = start_session(c, user, true, None, None, true).await?
    else {
        unreachable!("fixture sign-in has no sign-in proof");
    };
    Ok(*session)
}

/// Recheck any password proof and remembered device while holding the session writer.
pub async fn start_sign_in_session_for(
    c: &mut Ctx,
    user: User,
    proof: Option<SignInProof>,
    remembered_token: Option<String>,
    grant_sudo: bool,
) -> Result<SessionStart> {
    start_session(
        c,
        user,
        remembered_token.is_some(),
        proof,
        remembered_token,
        grant_sudo,
    )
    .await
}

async fn start_session(
    c: &mut Ctx,
    user: User,
    two_factor_verified: bool,
    proof: Option<SignInProof>,
    remembered_token: Option<String>,
    grant_sudo: bool,
) -> Result<SessionStart> {
    let existing_device_id = c.cookies.signed("device_id");
    let device_id = existing_device_id.clone().unwrap_or_else(new_device_id);
    let (user_agent, ip) = (
        c.request.user_agent().map(str::to_string),
        c.request.remote_ip()?.to_string(),
    );
    let user_id = user.id;
    let notify = c.app().mail.config.security_configured();
    let secrets = c.app().secrets.clone();
    #[cfg(feature = "test-support")]
    crate::authentication::test_hooks::run(
        &crate::authentication::test_hooks::BEFORE_SESSION_WRITE,
    )
    .await;
    let started = c
        .app()
        .db
        .write(move |tx| {
            if let Some(proof) = proof {
                let Some(user) = User::find_by_id(tx.conn(), user_id)? else {
                    return Ok(SessionStart::SignInInvalid);
                };
                if !proof.still_valid(tx.conn(), &secrets, &user, tx.now())? {
                    return Ok(SessionStart::SignInInvalid);
                }
            }
            if let Some(token) = remembered_token
                && campfire_db::TwoFactorRememberedDevice::find_valid(
                    tx,
                    Some(&token),
                    Some(user_id),
                )?
                .is_none()
            {
                return Ok(SessionStart::ChallengeRequired);
            }
            let attributes = NewSession {
                user_agent: user_agent.as_deref(),
                ip_address: Some(&ip),
                device_id: Some(&device_id),
                two_factor_verified,
            };
            crate::authentication::start_session(tx, user_id, attributes, notify)
                .map(|session| SessionStart::Started(Box::new(session)))
        })
        .await
        .map_err(Error::internal)?;
    if let SessionStart::Started(session) = &started {
        if existing_device_id.is_none()
            && let Some(device_id) = &session.device_id
        {
            set_device_cookie(c, device_id)?;
        }
        complete_sign_in(c, (**session).clone(), user, grant_sudo).await?;
    }
    Ok(started)
}

/// Install a new session after all required sign-in checks have passed.
///
/// Credentialed sign-ins (password, Google) pass `grant_sudo` and receive a session-bound
/// post-login sudo window once the session is two-step verified (or the member needs no second
/// step). A credentialed sign-in by an unenrolled member gets no sudo yet: the window is deferred
/// to the end of mandatory enrollment (`two_factor::setup_create`). Transfer-link sign-ins pass
/// `grant_sudo = false` and get neither.
pub async fn complete_sign_in(
    c: &mut Ctx,
    session: Session,
    user: User,
    grant_sudo: bool,
) -> Result<()> {
    let session_id = session.id;
    let verified = !user.requires_two_factor() || session.two_factor_verified();
    authenticated_as(c, session, Some(user), true).await?;
    let now = c.now();
    session_keys::clear_confirmations(c.session());
    match (grant_sudo, verified) {
        (true, true) => session_keys::mark_sudo_verified_for_session(c.session(), session_id, now),
        (true, false) => session_keys::defer_sudo_until_enrollment(c.session(), session_id, now),
        (false, _) => {}
    }
    c.form_authenticity_token();
    Ok(())
}

/// `ensure_device_cookie`: the browser's `device_id` (new-device sign-in alerts key on it), minted
/// on its first sign-in as `SecureRandom.hex(16)` in a signed, permanent, HttpOnly, SameSite=Lax
/// cookie.
pub fn ensure_device_cookie(c: &mut Ctx) -> Result<String> {
    if let Some(device_id) = c.cookies.signed("device_id") {
        return Ok(device_id);
    }
    let device_id = new_device_id();
    set_device_cookie(c, &device_id)?;
    Ok(device_id)
}

pub fn new_device_id() -> String {
    rand::random::<[u8; 16]>()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn set_device_cookie(c: &mut Ctx, device_id: &str) -> Result<()> {
    let cookie = Cookie::new(device_id)
        .permanent()
        .httponly()
        .same_site(Some(SameSite::Lax));
    c.cookies.set_signed("device_id", cookie)
}

/// `resume_session(session)`: refresh its activity (at most hourly), then authenticate as it.
///
/// Only a session due for its refresh goes to the database writer, so other requests don't queue
/// behind every write for nothing. The `session_token` cookie is re-signed on the same schedule
/// rather than on every request as Rails does, which keeps its 20-year expiry rolling without a
/// cookie on every response.
async fn resume_session(c: &mut Ctx, session: Session, user: Option<User>) -> Result<()> {
    let refresh = session.needs_resume(campfire_db::Timestamp::from_jiff(c.now()));
    let session = if refresh {
        let (user_agent, ip) = (
            c.request.user_agent().map(str::to_string),
            c.request.remote_ip()?.to_string(),
        );
        c.app()
            .db
            .write(move |tx| {
                let mut session = session;
                session.resume(tx, user_agent.as_deref(), Some(&ip))?;
                Ok(session)
            })
            .await
            .map_err(Error::internal)?
    } else {
        session
    };
    authenticated_as(c, session, user, refresh).await
}

/// `authenticated_as(session)`: `Current.session = session` (which sets `Current.user` to
/// `session.user`), `authenticated_by` session, and, with `set_cookie`, a fresh `session_token` cookie.
pub async fn authenticated_as(
    c: &mut Ctx,
    session: Session,
    user: Option<User>,
    set_cookie: bool,
) -> Result<()> {
    let user = match user {
        Some(user) => Some(user),
        None => {
            let user_id = session.user_id;
            c.app()
                .db
                .read(move |conn| User::find_by_id(conn, user_id))
                .await
                .map_err(Error::internal)?
        }
    };
    if set_cookie {
        set_authentication_cookie(c, &session)?;
    }
    c.set_current(CurrentSession(session));
    if let Some(user) = user {
        c.set_current(CurrentUser(user));
    }
    set_authenticated_by(c, AuthenticatedBy::Session);
    Ok(())
}

/// `cookies.signed.permanent[:session_token] = { value: session.token, httponly: true, same_site: :lax }`
fn set_authentication_cookie(c: &mut Ctx, session: &Session) -> Result<()> {
    let cookie = Cookie::new(session.token.clone())
        .permanent()
        .httponly()
        .same_site(Some(SameSite::Lax));
    c.cookies.set_signed("session_token", cookie)
}

/// `terminate_current_session`: destroy the session with the push subscriptions it enrolled,
/// reset the Rails session, drop the cookie, and disconnect the user's sockets
/// (`reset_remote_connections`, errors only logged).
pub async fn terminate_current_session(c: &mut Ctx) -> Result<()> {
    if let Some(session) = current_session(c).cloned() {
        c.app()
            .db
            .write(move |tx| {
                session.destroy(tx)?;
                PushSubscription::destroy_enrolled_by(tx, session.id, None)
            })
            .await
            .map_err(Error::internal)?;
    }
    c.reset_session();
    c.cookies.delete("session_token");
    if let Some(user) = current_user(c).cloned()
        && let Err(error) = c
            .app()
            .db
            .write(move |tx| {
                user.reset_remote_connections(tx);
                Ok(())
            })
            .await
    {
        tracing::warn!("Could not disconnect remote connections on sign out: {error}");
    }
    Ok(())
}

/// `post_authenticating_url`: `session.delete(:return_to_after_authenticating) || root_url`.
pub async fn post_authenticating_url(c: &mut Ctx) -> Result<String> {
    let stored = c.session().remove(session_keys::RETURN_TO_KEY);
    let url = match stored {
        Some(serde_json::Value::String(url)) => url,
        Some(serde_json::Value::Null) | None => c.url_for(&campfire_routes::root()),
        Some(other) => other.to_string(),
    };
    post_authentication_destination(c, url).await
}

/// Map a saved local destination after the final factor, preserving an existing SPA return.
pub async fn post_authentication_destination(c: &Ctx, url: String) -> Result<String> {
    let Some(user) = current_user(c) else {
        return Ok(url);
    };
    if !next_ui(c, user).await? {
        return Ok(url);
    }
    let Some(local) = campfire_app::integrations::google::sign_in::safe_return_path(
        Some(&url),
        &c.request.host(),
    ) else {
        return Ok(url);
    };
    let (path, query) = local
        .split_once('?')
        .map_or((local.as_str(), None), |(path, query)| (path, Some(query)));
    let confirmed = if campfire_spa::screens::room_show_id(path).is_some() {
        Some(confirmed_room_query(c, path, query).await?)
    } else {
        None
    };
    for screen in campfire_spa::screens::SCREENS {
        let spa = match confirmed {
            Some(confirmed) if screen.endpoint == "rooms#show" => {
                campfire_spa::screens::spa_url_confirmed(screen.endpoint, path, query, confirmed)
            }
            _ => campfire_spa::screens::spa_url(screen.endpoint, path, query),
        };
        if let Some(spa) = spa {
            return Ok(c.url_for(&spa));
        }
    }
    Ok(url)
}

// --- Sudo mode (app/controllers/concerns/sudo_mode.rb) ---------------------------------------------

/// `SudosController`: `rate_limit to: 10, within: 3.minutes, only: %i[ create google ], with: ->
/// { render_sudo_rejection }` (a 429 with "Too many confirmation attempts. Try again in a few
/// minutes."). Counted per `request.remote_ip` in the shared store.
#[allow(dead_code)]
pub fn sudo_rate_limit() -> campfire_kit::RateLimit {
    campfire_kit::RateLimit::new("sudos", 10, jiff::SignedDuration::from_mins(3))
}

/// `require_sudo_mode`: through when the session confirmed its member less than
/// [`session_keys::SUDO_TIMEOUT`] ago; otherwise stashes this request to continue after
/// confirming (`store_sudo_pending_request`) and redirects to `new_sudo_url`.
#[allow(dead_code)]
pub async fn require_sudo_mode(c: &mut Ctx) -> Result<()> {
    sudo::require_sudo_mode(c).await
}

/// `deny_bots`: 403 for bot-key and bot-reply-token requests.
pub fn deny_bots(c: &mut Ctx) -> Result<()> {
    if matches!(
        authenticated_by(c),
        AuthenticatedBy::BotKey | AuthenticatedBy::BotReply
    ) {
        return halt(head(StatusCode::FORBIDDEN));
    }
    Ok(())
}

/// `deny_agent_tokens`: 403 for agent-token requests.
pub fn deny_agent_tokens(c: &mut Ctx) -> Result<()> {
    if authenticated_by(c) == AuthenticatedBy::AgentToken {
        return halt(head(StatusCode::FORBIDDEN));
    }
    Ok(())
}

// --- Authorization -----------------------------------------------------------------------------

/// `ensure_can_administer`: 403 unless `Current.user.can_administer?` (no record).
pub fn ensure_can_administer(c: &mut Ctx) -> Result<()> {
    let allowed = current_user(c).is_some_and(|user| user.can_administer(None, false));
    if !allowed {
        return halt(head(StatusCode::FORBIDDEN));
    }
    Ok(())
}

// --- AllowBrowser --------------------------------------------------------------------------------

/// `allow_browser versions: VERSIONS, block: -> { render template: "sessions/incompatible_browser" }`
pub async fn allow_browser(c: &mut Ctx) -> Result<()> {
    if platform::browser_blocked(c.request.user_agent()) {
        return halt(render_incompatible_browser(c)?);
    }
    Ok(())
}

/// `render template: "sessions/incompatible_browser"` (200), as a page of its own. Rendered from
/// a before-action, so it's this full HTML document whatever the request format, frame or
/// controller: a blocked browser gets it for /webmanifest.json, /service-worker.js or
/// `Accept: application/json` alike (verified against the reference), never a 406. The browsers it
/// is for can't run the SPA, so it loads no script and no stylesheet: its style is inline, under
/// the request's CSP nonce, and its only requests are the browser logos.
fn render_incompatible_browser(c: &mut Ctx) -> Result {
    let title = if platform(c).apple_messages() {
        "Smartfire"
    } else {
        "Unsupported browser"
    };
    let nonce = c.content_security_policy_nonce();
    let html = incompatible_browser_page(title, nonce.as_deref());
    Ok(c.render_as(StatusCode::OK, campfire_kit::response::HTML_UTF8, html))
}

fn incompatible_browser_page(title: &str, nonce: Option<&str>) -> String {
    use std::fmt::Write;

    let nonce = nonce
        .map(|nonce| format!(" nonce=\"{}\"", campfire_richtext::ruby::html_escape(nonce)))
        .unwrap_or_default();
    let mut browsers = String::new();
    for (browser, version) in platform::ALLOW_BROWSER_VERSIONS {
        let logo = campfire_static_assets::asset_path(&format!("browsers/{browser}.svg"));
        let name = format!("{}{}", browser[..1].to_ascii_uppercase(), &browser[1..]);
        write!(
            browsers,
            "<li><img src=\"{logo}\" alt=\"\" aria-hidden=\"true\" width=\"56\" height=\"56\"><strong>{name}</strong><span>{version}+</span></li>"
        )
        .unwrap();
    }
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n<style{nonce}>{INCOMPATIBLE_BROWSER_STYLE}</style>\n</head>\n<body>\n\
         <main>\n<h1>Upgrade to a supported web browser</h1>\n\
         <p>Smartfire requires a modern web browser. Please use one of the browsers listed below and make sure auto-updates are enabled.</p>\n\
         <ul>{browsers}</ul>\n</main>\n</body>\n</html>\n"
    )
}

/// The page's own style, for browsers that predate the features the rest of the app relies on:
/// hex colours, physical properties and flexbox with margins, no custom properties, `gap`,
/// `:has()`, `oklch()` or `@layer`.
const INCOMPATIBLE_BROWSER_STYLE: &str = "\
*{box-sizing:border-box}\
body{margin:0;padding:40px 16px;min-height:100vh;background:#f7f8f9;color:#1c1e24;\
font-family:-apple-system,BlinkMacSystemFont,\"Segoe UI\",Roboto,Helvetica,Arial,sans-serif;line-height:1.5}\
main{max-width:50ch;margin:0 auto;padding:2em;background:#fff;border:1px solid #e2e4e8;border-radius:0.8em;\
box-shadow:0 0.4em 1.6em rgba(0,0,0,0.18);text-align:center}\
h1{margin:0 0 1rem;font-size:1.8rem;line-height:1.2}\
p{margin:0}\
ul{display:flex;flex-wrap:wrap;justify-content:center;margin:1rem -0.5ch 0;padding:0;list-style:none}\
li{display:flex;flex-direction:column;align-items:center;width:20%;min-width:8ch;margin:1rem 0.5ch 0}\
img{display:block;width:7ch;height:auto;margin-bottom:0.5rem}\
@media (prefers-color-scheme:dark){body{background:#16181c;color:#e7e9ee}main{background:#22252b;border-color:#33373d}}";

// --- SetPlatform -------------------------------------------------------------------------------

/// `platform` (`helper_method`): `ApplicationPlatform.new(request.user_agent)`.
pub fn platform(c: &Ctx) -> platform::ApplicationPlatform {
    platform::ApplicationPlatform::new(c.request.user_agent())
}

// --- TrackedRoomVisit ----------------------------------------------------------------------------

/// `remember_last_room_visited`: `cookies.permanent[:last_room] = @room.id`.
///
/// Only when it changes: Rails sets it on every room page.
pub fn remember_last_room_visited(c: &mut Ctx, room_id: i64) {
    let room_id = room_id.to_string();
    if c.cookies.get("last_room") != Some(room_id.as_str()) {
        c.cookies.set("last_room", Cookie::new(room_id).permanent());
    }
}

/// The `last_room` cookie's room, then the user's oldest room. Both require an
/// unclosed membership.
pub async fn last_room_visited(c: &Ctx) -> Result<Option<Room>> {
    let Some(user_id) = current_user(c).map(|user| user.id) else {
        return Ok(None);
    };
    // `find_by(id: cookies[:last_room])` casts the cookie like an integer column would.
    let last_room = c.cookies.get("last_room").and_then(cast_integer);
    c.app()
        .db
        .read(move |conn| {
            if let Some(room_id) = last_room
                && let Some(room) = Room::find_with_unclosed_membership(conn, user_id, room_id)?
            {
                return Ok(Some(room));
            }
            Room::original_for_user(conn, user_id)
        })
        .await
        .map_err(Error::internal)
}

// --- RoomScoped ----------------------------------------------------------------------------------

/// `RoomScoped#set_room`: memberships joined to `Room.alive`, 404
/// otherwise. Returns the membership and its room.
pub async fn set_room(c: &mut Ctx) -> Result<(Membership, Room)> {
    let user_id = require_current_user(c)?.id;
    let Some(room_id) = c.param_str("room_id").and_then(cast_integer) else {
        return Err(Error::NotFound);
    };
    c.app()
        .db
        .read(move |conn| {
            let Some(membership) = Membership::find_by_room_and_user(conn, room_id, user_id)?
            else {
                return Ok(None);
            };
            let room = membership.room(conn)?;
            if room.deleted() {
                return Ok(None);
            }
            Ok(Some((membership, room)))
        })
        .await
        .map_err(Error::internal)?
        .ok_or(Error::NotFound)
}

// --- Helpers -------------------------------------------------------------------------------------

/// `head status` from a before-action. Rails sets the controller's `formats` only after the
/// before-callbacks have run (`AbstractController::Callbacks#process_action` wraps
/// `ActionController::Rendering#process_action`), so a `head` there falls back to `Mime[:html]`
/// whatever the request format: `text/html`, no charset. (A `head` inside the action itself uses
/// the request format: that's `c.head`.)
pub fn head(status: StatusCode) -> campfire_kit::Response {
    let response = campfire_kit::Response::new(status);
    if matches!(status.as_u16(), 100..=199 | 204 | 205 | 304) {
        response
    } else {
        response.content_type("text/html")
    }
}

/// ActiveModel's integer cast of a string attribute value (`"12abc"` → 12, `"abc"` → nil).
pub fn cast_integer(value: &str) -> Option<i64> {
    let value = value.trim_start();
    let (sign, digits) = match value.as_bytes().first() {
        Some(b'-') => (-1, &value[1..]),
        Some(b'+') => (1, &value[1..]),
        _ => (1, value),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i64>().ok().map(|n| sign * n)
}

/// Ruby's `String#strip` (ASCII whitespace and NUL).
fn ruby_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace() || c == '\u{b}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casts_integers_like_active_model() {
        assert_eq!(cast_integer("12"), Some(12));
        assert_eq!(cast_integer("12abc"), Some(12));
        assert_eq!(cast_integer(" -3"), Some(-3));
        assert_eq!(cast_integer("abc"), None);
        assert_eq!(cast_integer(""), None);
    }

    #[test]
    fn to_i_like_ruby() {
        assert_eq!(ruby_to_i("1717243200000"), 1717243200000);
        assert_eq!(ruby_to_i(" +12abc"), 12);
        assert_eq!(ruby_to_i("\t\n\u{b}\u{c}\r 7"), 7);
        assert_eq!(ruby_to_i("\u{a0}5"), 0);
        assert_eq!(ruby_to_i("abc"), 0);
        assert_eq!(ruby_to_i("-5"), -5);
        assert_eq!(ruby_to_i("--5"), 0);
        assert_eq!(ruby_to_i("5_6"), 56);
        assert_eq!(ruby_to_i("5__6"), 5);
        assert_eq!(ruby_to_i("_5"), 0);
        assert_eq!(ruby_to_i("0__5"), 0);
        assert_eq!(ruby_to_i("-0d5"), -5);
        assert_eq!(ruby_to_i("0d_5"), 0);
        assert_eq!(ruby_to_i("0x5"), 0);
        assert_eq!(ruby_to_i("99999999999999999999"), i64::MAX);
    }

    #[test]
    fn before_builders() {
        let before = Before::default()
            .allow_bot_access()
            .skip_forgery_protection();
        assert_eq!(before.authentication, Authentication::Required);
        assert!(!before.deny_bots);
        assert!(!before.forgery_protection);
        assert_eq!(
            Before::default()
                .require_unauthenticated_access()
                .authentication,
            Authentication::RequireUnauthenticated
        );
    }
}
