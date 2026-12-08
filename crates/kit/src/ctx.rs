//! `Ctx`: everything a controller action touches, in place of a Rails controller instance.

use std::path::Path;

use axum::body::Bytes;
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{Extensions, HeaderMap, Method, StatusCode};
use jiff::Timestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::app::Kit;
use crate::clock::{self, SharedClock};
use crate::cookies::CookieJar;
use crate::csrf::{self, AuthenticityTokens, RealToken};
use crate::deflater::splice::PageParts;
use crate::format::{self, Format, InvalidMimeType, NegotiationInput};
use crate::params::{Param, ParamMap};
use crate::rate_limit::RateLimit;
use crate::request::Request;
use crate::response::{self, Body, CacheControl, ExpiresIn, Response, SendBody, SendOptions};
use crate::session::{Flash, Session};
use crate::{Error, Result};

#[derive(Clone)]
struct RescueNotFound;

pub struct Ctx {
    pub request: Request,
    /// `params`: body params, then query params, then path params, merged like Rails.
    pub params: ParamMap,
    pub query_params: ParamMap,
    pub request_params: ParamMap,
    pub path_params: ParamMap,
    pub cookies: CookieJar,
    /// Response headers set before the response exists (e.g. `X-Version` in a before-action).
    /// Merged into the final response without overriding what it already sets.
    pub headers: HeaderMap,
    /// `response.cache_control`, applied to the final response.
    pub cache_control: CacheControl,
    session: Session,
    flash: Option<Flash>,
    session_cookie_overflow_response: Option<std::sync::Mutex<Response>>,
    kit: Kit,
    extensions: Extensions,
    action_started: bool,
    marked_for_same_origin_verification: bool,
    /// `request.env["action_controller.csrf_token"]`: the session's CSRF token once read (or
    /// generated), stored into the session when the request commits.
    csrf_token: Option<String>,
    /// `request.content_security_policy_nonce`, memoized for the request.
    csp_nonce: Option<String>,
    /// A CSRF token or CSP nonce went into the body, which is then unique to this request.
    session_bound_body: bool,
    formats: Option<std::result::Result<Vec<Format>, InvalidMimeType>>,
    rendered_format: Option<Format>,
    live: bool,
    /// The validated, spooled body of an [`crate::unparsed_action`].
    unread_body: Option<tokio::fs::File>,
    // Body is Send but not Sync; shared references to Ctx must remain Send.
    streaming_body: Option<std::sync::Mutex<axum::body::Body>>,
    spooled_params_pending: bool,
}

/// Options for `redirect_to`.
#[derive(Debug, Clone, Default)]
pub struct Redirect {
    /// Defaults to 302 Found, like Rails.
    pub status: Option<StatusCode>,
    pub notice: Option<String>,
    pub alert: Option<String>,
    pub allow_other_host: bool,
}

/// Validators for `fresh_when` / `stale?`.
#[derive(Debug, Clone, Default)]
pub struct Freshness {
    /// The weak ETag validator, already expanded to a cache key (e.g. `record.cache_key_with_version`).
    pub etag: Option<String>,
    pub strong_etag: Option<String>,
    pub last_modified: Option<Timestamp>,
    pub public: bool,
    /// The template digest `ETagWithTemplateDigest` would add.
    pub template: Option<String>,
}

impl Freshness {
    pub fn etag(validator: impl Into<String>) -> Self {
        Self {
            etag: Some(validator.into()),
            ..Self::default()
        }
    }
}

/// Provisional session + CSRF state returned by [`Ctx::snapshot_session`].
#[derive(Debug, Clone)]
pub struct SessionCheckpoint {
    session: crate::session::SessionSnapshot,
    csrf_token: Option<String>,
}

impl Ctx {
    pub(crate) fn new(
        kit: Kit,
        request: Request,
        path_params: ParamMap,
        query_params: ParamMap,
        request_params: ParamMap,
        cookies: CookieJar,
    ) -> Self {
        let mut params = request_params.clone();
        params.merge(&query_params);
        params.merge(&path_params);
        let session = Session::new(kit.config().session.clone());
        Self {
            request,
            params,
            query_params,
            request_params,
            path_params,
            cookies,
            headers: HeaderMap::new(),
            cache_control: CacheControl::default(),
            session,
            flash: None,
            session_cookie_overflow_response: None,
            kit,
            extensions: Extensions::new(),
            action_started: false,
            marked_for_same_origin_verification: false,
            csrf_token: None,
            csp_nonce: None,
            session_bound_body: false,
            formats: None,
            rendered_format: None,
            live: false,
            unread_body: None,
            streaming_body: None,
            spooled_params_pending: false,
        }
    }

    pub(crate) fn leave_body_unread(&mut self, body: tokio::fs::File) {
        self.unread_body = Some(body);
    }

    pub(crate) fn leave_body_streaming(&mut self, body: axum::body::Body) {
        self.streaming_body = Some(std::sync::Mutex::new(body));
    }

    /// Count a streamed upload's bytes as they arrive, stopping before writing a chunk that
    /// exceeds the action's limit or the configured request limit.
    pub async fn spool_body(&mut self, limit: usize) -> Result<()> {
        let limit = self
            .kit
            .config()
            .max_body_bytes
            .map_or(limit, |configured| configured.min(limit));
        if let Some(body) = self.streaming_body.take() {
            let body = body
                .into_inner()
                .map_err(|error| Error::internal(anyhow::anyhow!(error.to_string())))?;
            self.unread_body = crate::body::validate_unparsed(body, Some(limit))
                .await
                .map_err(|error| Error::Status(error.status()))?;
            self.defer_spooled_params();
        }
        Ok(())
    }

    pub(crate) fn defer_spooled_params(&mut self) {
        self.spooled_params_pending = true;
    }

    /// Validate a spooled action's pending JSON after its authentication/before-action gates,
    /// as DiskController does when it first accesses params[:encoded_token].
    pub async fn parse_spooled_params(&mut self) -> Result<()> {
        if !self.spooled_params_pending {
            return Ok(());
        }
        self.spooled_params_pending = false;
        let parsed = crate::body::parse_spooled(&self.request.headers, self.unread_body.as_mut())
            .await
            .map_err(|error| Error::Status(error.status()))?;
        self.request_params = parsed.params?;
        self.params = self.request_params.clone();
        self.params.merge(&self.query_params);
        self.params.merge(&self.path_params);
        Ok(())
    }

    /// Take a validated upload without buffering it in memory. Unparsed actions rewind
    /// it; spooled actions retain Rails' position after parameter parsing. Buffered
    /// actions use their already-buffered `raw_post` instead.
    pub async fn take_body_file(&mut self) -> std::io::Result<std::fs::File> {
        use tokio::io::{AsyncSeekExt, AsyncWriteExt};

        if let Some(file) = self.unread_body.take() {
            return Ok(file.into_std().await);
        }
        let file = tokio::task::spawn_blocking(tempfile::tempfile)
            .await
            .map_err(std::io::Error::other)??;
        let mut file = tokio::fs::File::from_std(file);
        file.write_all(self.request.raw_post()).await?;
        file.seek(std::io::SeekFrom::Start(0)).await?;
        Ok(file.into_std().await)
    }

    /// `request.body.read(limit)`: at most the first `limit` bytes of the body. An
    /// [`crate::unparsed_action`]'s body has already been validated and spooled before the
    /// action ran: those bytes are kept and the rest is dropped. Any other action's
    /// comes from `raw_post`.
    pub async fn read_body(&mut self, limit: usize) -> bytes::Bytes {
        use tokio::io::AsyncReadExt;

        let Some(body) = self.unread_body.take() else {
            let raw = self.request.raw_post();
            return raw.slice(..raw.len().min(limit));
        };
        let mut read = Vec::new();
        let _ = body.take(limit as u64).read_to_end(&mut read).await;
        read.into()
    }

    pub fn kit(&self) -> &Kit {
        &self.kit
    }

    /// The application state given to [`Kit::new`].
    pub fn state<S: Send + Sync + 'static>(&self) -> &S {
        self.kit.state::<S>()
    }

    pub fn clock(&self) -> &SharedClock {
        self.kit.clock()
    }

    pub fn now(&self) -> Timestamp {
        self.kit.clock().now()
    }

    // --- Current attributes ----------------------------------------------------------------

    /// Store a per-request value such as the current user or session (`Current.user = ...`).
    pub fn set_current<T: Clone + Send + Sync + 'static>(&mut self, value: T) {
        self.extensions.insert(value);
    }

    pub fn current<T: Clone + Send + Sync + 'static>(&self) -> Option<&T> {
        self.extensions.get::<T>()
    }

    pub fn current_mut<T: Clone + Send + Sync + 'static>(&mut self) -> Option<&mut T> {
        self.extensions.get_mut::<T>()
    }

    pub fn take_current<T: Clone + Send + Sync + 'static>(&mut self) -> Option<T> {
        self.extensions.remove::<T>()
    }

    // --- Params ------------------------------------------------------------------------------

    pub fn param(&self, key: &str) -> Option<&Param> {
        self.params.get(key)
    }

    pub fn param_str(&self, key: &str) -> Option<&str> {
        self.params.str(key)
    }

    /// `wrap_parameters format: [:json]`: for a JSON request, nest the body params under `key`
    /// unless it's already there. `include` is the model's attribute names when it has a model.
    pub fn wrap_parameters(&mut self, key: &str, include: Option<&[&str]>) {
        let is_json = format::content_mime_type(self.request.content_type())
            .ok()
            .flatten()
            == Some(&format::JSON);
        if !is_json || self.params.contains_key(key) {
            return;
        }
        let wrapped: ParamMap = self
            .request_params
            .iter()
            .filter(|(k, _)| match include {
                Some(include) => include.contains(&k.as_str()),
                None => !["authenticity_token", "_method", "utf8"].contains(&k.as_str()),
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.params.insert(key, Param::Hash(wrapped.clone()));
        self.request_params.insert(key, Param::Hash(wrapped));
    }

    // --- Session and flash ---------------------------------------------------------------------

    /// `session`, loaded from the cookie on first use.
    pub fn session(&mut self) -> &mut Session {
        self.session.load(&self.cookies)
    }

    /// Check the real cookie serializer's bound without committing a preview.
    /// A controller may discard optional replay data before the final response.
    pub fn session_cookie_fits(&mut self) -> bool {
        let now = self.now();
        self.session.load(&self.cookies);
        let mut session = self.session.clone();
        if let Some(token) = self.csrf_token.clone() {
            session.insert(csrf::SESSION_KEY, token);
        }
        session.commit(&mut self.cookies.clone(), now).is_ok()
    }

    /// Preview the real serializer and wire encoding, reserving room for later requests.
    pub fn session_cookie_fits_with_headroom(&mut self, bytes: usize) -> bool {
        let now = self.now();
        let mut session = self.session().clone();
        if let Some(flash) = &self.flash {
            session.insert(
                "flash",
                flash.to_session_value().unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(token) = &self.csrf_token {
            session.insert(csrf::SESSION_KEY, token.clone());
        }
        let mut cookies = self.cookies.clone();
        session.preview_commit(&mut cookies, now).is_ok()
            && cookies
                .set_cookie_headers(self.request.is_ssl(), &self.request.host())
                .iter()
                .all(|cookie| cookie.len().saturating_add(bytes) < crate::cookies::MAX_COOKIE_SIZE)
    }

    /// Opt into a protocol refusal if the final session write overflows. Recovery clears
    /// the cookie session, including flash and CSRF, before emitting the supplied response.
    pub fn on_session_cookie_overflow(&mut self, response: Response) {
        self.session_cookie_overflow_response = Some(std::sync::Mutex::new(response));
    }

    /// `reset_session`: new session id, no data, no flash, and a new CSRF token when one is next
    /// needed (`reset_csrf_token`).
    pub fn reset_session(&mut self) {
        self.session.reset();
        self.flash = None;
        self.csrf_token = None;
    }

    /// Capture the session and cached CSRF token so provisional writes can be rolled back cleanly
    /// without emitting a `Set-Cookie` header.
    pub fn snapshot_session(&self) -> SessionCheckpoint {
        SessionCheckpoint {
            session: self.session.snapshot(),
            csrf_token: self.csrf_token.clone(),
        }
    }

    /// Restore a checkpoint from [`Self::snapshot_session`].
    pub fn restore_session(&mut self, checkpoint: SessionCheckpoint) {
        self.session.restore(checkpoint.session);
        self.csrf_token = checkpoint.csrf_token;
    }

    /// Snapshot for rendering without accessing Rails' lazy flash hash. Merely
    /// preparing a frame context must not initialize and sweep saved flash.
    pub fn peek_flash(&mut self) -> Flash {
        self.flash
            .clone()
            .unwrap_or_else(|| Flash::from_session_value(self.session().get("flash")))
    }

    /// `flash`, loaded from the session on first use.
    pub fn flash(&mut self) -> &mut Flash {
        if self.flash.is_none() {
            let stored = self.session().get("flash").cloned();
            self.flash = Some(Flash::from_session_value(stored.as_ref()));
        }
        self.flash.as_mut().unwrap()
    }

    // --- Forgery protection ---------------------------------------------------------------------

    /// The `verify_authenticity_token` before-action (`protect_from_forgery with: :exception`):
    /// GET and HEAD pass; anything else needs an acceptable `Origin` and a valid token in the
    /// `authenticity_token` param or the `X-CSRF-Token` header (see [`crate::csrf`]).
    pub fn verify_authenticity_token(&mut self) -> Result<()> {
        self.marked_for_same_origin_verification = self.request.is_get();
        if self.request.is_get() || self.request.is_head() {
            return Ok(());
        }
        let valid_origin = self.valid_request_origin()?;
        if valid_origin && self.any_authenticity_token_valid() {
            return Ok(());
        }
        let message = if valid_origin {
            "Can't verify CSRF token authenticity.".to_string()
        } else {
            format!(
                "HTTP Origin header ({}) didn't match request.base_url ({})",
                self.request.origin().unwrap_or(""),
                self.request.base_url()
            )
        };
        tracing::warn!("{message}");
        Err(Error::InvalidAuthenticityToken(message))
    }

    fn valid_request_origin(&self) -> Result<bool> {
        if !self.kit.config().forgery_protection_origin_check {
            return Ok(true);
        }
        csrf::valid_request_origin(self.request.origin(), &self.request.base_url()).map_err(|_| {
            Error::InvalidAuthenticityToken("The browser returned a 'null' origin".into())
        })
    }

    /// `any_authenticity_token_valid?` over `[params[:authenticity_token], request.x_csrf_token]`.
    fn any_authenticity_token_valid(&mut self) -> bool {
        let candidates: Vec<String> = [
            self.params.str(csrf::PARAM),
            self.request.header(csrf::HEADER),
        ]
        .into_iter()
        .flatten()
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect();
        if candidates.is_empty() {
            return false;
        }
        let real = self.real_csrf_token();
        let (path, method) = (
            self.request.path().to_string(),
            self.request.method.as_str().to_string(),
        );
        candidates
            .iter()
            .any(|token| real.is_valid(token, &path, &method))
    }

    /// `real_csrf_token`: the session's token, or a new one (kept for this request and stored
    /// into the session when it commits).
    fn real_csrf_token(&mut self) -> RealToken {
        if self.csrf_token.is_none() {
            let stored = self
                .session()
                .get_str(csrf::SESSION_KEY)
                .map(str::to_string);
            self.csrf_token = Some(stored.unwrap_or_else(csrf::generate));
        }
        match self.csrf_token.as_deref().and_then(RealToken::decode) {
            Some(token) => token,
            // Not base64, which only a session written by something else could hold (Rails
            // raises): start over with a new token.
            None => {
                let token = csrf::generate();
                self.csrf_token = Some(token.clone());
                RealToken::decode(&token).expect("generated tokens are base64")
            }
        }
    }

    /// `form_authenticity_token`: the masked global token. Reading it also makes sure the session
    /// holds the token when the request commits (what `start_new_session_for` relies on).
    pub fn form_authenticity_token(&mut self) -> String {
        self.real_csrf_token().masked(None)
    }

    /// `form_authenticity_token(form_options: { action:, method: })`: a per-form token.
    pub fn form_authenticity_token_for(&mut self, action: &str, method: &str) -> String {
        self.authenticity_tokens().for_form(action, method)
    }

    /// The tokens a page's views embed (`csrf_meta_tags`, forms and `button_to`), bound to this
    /// request's session and path. The session gets the token when the request commits, and the
    /// response body is marked as unique to this request.
    pub fn authenticity_tokens(&mut self) -> AuthenticityTokens {
        self.session_bound_body = true;
        let real = self.real_csrf_token();
        AuthenticityTokens::new(real, self.request.path())
    }

    // --- Rate limiting ---------------------------------------------------------------------------

    /// `rate_limit to:, within:, by:, with:` as a before-action: counts this request under `by`
    /// (`request.remote_ip` when `None`) and says whether it's over the limit, for the caller to
    /// run its `with:`.
    pub fn rate_limited(&mut self, limit: &RateLimit, by: Option<&str>) -> Result<bool> {
        let by = match by {
            Some(by) => by.to_string(),
            None => self.request.remote_ip()?.to_string(),
        };
        let now = self.now();
        Ok(limit.exceeded(self.kit.rate_limits(), &by, now))
    }

    /// `rate_limit` with the default `with:` (`raise ActionController::TooManyRequests`, a 429).
    pub fn rate_limit(&mut self, limit: &RateLimit) -> Result<()> {
        if self.rate_limited(limit, None)? {
            Err(Error::Status(StatusCode::TOO_MANY_REQUESTS))
        } else {
            Ok(())
        }
    }

    // --- Content Security Policy -----------------------------------------------------------------

    /// `content_security_policy_nonce` for a view (`csp_meta_tag`, `javascript_importmap_tags`):
    /// `None` without a policy nonce generator.
    pub fn content_security_policy_nonce(&mut self) -> Option<String> {
        let nonce = self.csp_nonce();
        self.session_bound_body |= nonce.is_some();
        nonce
    }

    /// `request.content_security_policy_nonce`: generated from the session id Rails would see at
    /// this point (`request.session.id`), then kept for the rest of the request.
    fn csp_nonce(&mut self) -> Option<String> {
        if self.csp_nonce.is_none() {
            let policy = self.kit.config().content_security_policy.clone()?;
            let session_id = self.session.public_id(&self.cookies);
            self.csp_nonce = policy.generate_nonce(session_id.as_deref());
        }
        self.csp_nonce.clone()
    }

    /// `ActionDispatch::ContentSecurityPolicy::Middleware`: the policy header on a controller
    /// response, except a 304 or one that already carries a policy.
    fn apply_content_security_policy(&mut self, response: &mut Response) {
        let Some(policy) = self.kit.config().content_security_policy.clone() else {
            return;
        };
        let present = [
            "content-security-policy",
            "content-security-policy-report-only",
        ]
        .iter()
        .any(|name| response.headers.contains_key(*name));
        if response.status == StatusCode::NOT_MODIFIED || present {
            return;
        }
        let nonce = self.csp_nonce();
        if let Ok(value) = HeaderValue::from_str(&policy.build(nonce.as_deref())) {
            response
                .headers
                .insert(HeaderName::from_static(policy.header_name()), value);
        }
    }

    // --- Formats -------------------------------------------------------------------------------

    /// `request.formats`; an invalid `Accept` header is a 406 like Rails' `InvalidType`.
    pub fn formats(&mut self) -> Result<Vec<Format>> {
        if self.formats.is_none() {
            self.formats = Some(format::formats(&self.negotiation_input()));
        }
        self.formats
            .clone()
            .unwrap()
            .map_err(|_| Error::UnknownFormat)
    }

    fn negotiation_input(&self) -> NegotiationInput<'_> {
        NegotiationInput {
            format_param: self.params.str("format"),
            accept: self.request.header("accept"),
            content_type: self.request.content_type(),
            path: self.request.path(),
            xhr: self.request.is_xhr(),
        }
    }

    /// `_set_vary_header`, which every `render` runs (not `head` or `redirect_to`): `Vary: Accept`
    /// when the format came from the `Accept` header, unless the response already varies.
    pub fn set_vary_header(&self, response: Response) -> Response {
        if response.headers.contains_key(header::VARY)
            || !format::should_apply_vary_header(&self.negotiation_input())
        {
            return response;
        }
        response.header(header::VARY, "Accept")
    }

    /// `request.format`: the first format; `None` is Rails' `Mime::NullType`.
    pub fn format(&mut self) -> Result<Option<Format>> {
        Ok(self.formats()?.first().copied())
    }

    /// `respond_to do |format| ... end`: pick the first format the client accepts among
    /// `offered` (in the order the block declares them), or 406 via `UnknownFormat`.
    pub fn respond_to(&mut self, offered: &[Format]) -> Result<Format> {
        let formats = self.formats()?;
        let chosen = format::negotiate(&formats, offered).ok_or(Error::UnknownFormat)?;
        let chosen = if *chosen == format::ALL {
            offered.first().copied().unwrap_or(&format::HTML)
        } else {
            chosen
        };
        self.rendered_format = Some(chosen);
        Ok(chosen)
    }

    /// The format a render will use: the `respond_to` choice, else the first request format.
    pub fn rendered_format(&mut self) -> Format {
        if let Some(format) = self.rendered_format {
            return format;
        }
        match self.formats().ok().and_then(|f| f.first().copied()) {
            Some(format) if *format != format::ALL => format,
            _ => &format::HTML,
        }
    }

    // --- Rendering -----------------------------------------------------------------------------

    /// `render html:` / a template, as `text/html; charset=utf-8`.
    pub fn render_html(&mut self, status: StatusCode, html: impl Into<Bytes>) -> Response {
        self.render_as(status, response::HTML_UTF8, html)
    }

    /// `render` with an explicit content type (`render json:`, `send_data`, ...).
    pub fn render_as(
        &mut self,
        status: StatusCode,
        content_type: &str,
        body: impl Into<Bytes>,
    ) -> Response {
        self.set_vary_header(Response::with_body(status, content_type, body))
    }

    pub fn html(&mut self, html: impl Into<Bytes>) -> Response {
        self.render_html(StatusCode::OK, html)
    }

    /// A rendered template, labelled with *the template's* format: Rails sets `rendered_format`
    /// from the template the lookup found, not from the request, so an `.html.erb`-only action
    /// answers `text/html` even when the `Accept` header prefers another type. Pick the template
    /// with [`Ctx::respond_to`] (the implicit render's lookup) when an action has several.
    pub fn render(
        &mut self,
        status: StatusCode,
        template: Format,
        body: impl Into<Bytes>,
    ) -> Response {
        self.rendered_format = Some(template);
        self.render_as(status, &format!("{}; charset=utf-8", template.string), body)
    }

    /// `render json:`
    pub fn json<T: Serialize + ?Sized>(
        &mut self,
        status: StatusCode,
        value: &T,
    ) -> Result<Response> {
        let body = serde_json::to_vec(value).map_err(Error::internal)?;
        Ok(self.render_as(status, response::JSON_UTF8, body))
    }

    /// `head status`: no body; a bare content type (no charset) unless the status has no content.
    pub fn head(&mut self, status: StatusCode) -> Response {
        let mut response = Response::new(status);
        if !matches!(status.as_u16(), 100..=199 | 204 | 205 | 304) {
            let format = self.rendered_format();
            response = response.content_type(format.string);
        }
        response
    }

    /// Controller-level `rescue_from ActiveRecord::RecordNotFound { head :not_found }`.
    /// Routing errors and controllers without this rescue retain PublicExceptions rendering.
    /// Call [`Ctx::start_action`] after the controller's before-actions have succeeded.
    pub fn rescue_not_found(&mut self) {
        self.extensions.insert(RescueNotFound);
    }

    /// End the before-action chain. Rails' Rendering#process_action selects request
    /// formats here, inside AbstractController::Callbacks; an earlier rescue uses HTML.
    pub fn start_action(&mut self) {
        self.action_started = true;
    }

    /// `head status, location: url`
    pub fn head_with_location(&mut self, status: StatusCode, location: &str) -> Result<Response> {
        let location = self.compute_location(location)?;
        Ok(self.head(status).header(header::LOCATION, &location))
    }

    /// `redirect_to location` (302).
    pub fn redirect_to(&mut self, location: &str) -> Result<Response> {
        self.redirect_to_with(location, Redirect::default())
    }

    /// `redirect_to location, status:, notice:, alert:, allow_other_host:`
    pub fn redirect_to_with(&mut self, location: &str, options: Redirect) -> Result<Response> {
        if let Some(notice) = options.notice {
            self.flash().set_notice(notice);
        }
        if let Some(alert) = options.alert {
            self.flash().set_alert(alert);
        }
        let location = self.compute_location(location)?;
        if location
            .bytes()
            .any(|b| matches!(b, 0x00..=0x08 | 0x0A..=0x1F))
        {
            return Err(Error::UnsafeRedirect(format!(
                "The redirect URL {location} contains illegal characters"
            )));
        }
        if !options.allow_other_host && !self.url_host_allowed(&location) {
            return Err(Error::UnsafeRedirect(format!(
                "Unsafe redirect to {location:?}"
            )));
        }
        Ok(Response::new(options.status.unwrap_or(StatusCode::FOUND))
            .content_type(response::HTML_UTF8)
            .header(header::LOCATION, &location))
    }

    /// `redirect_back_or_to fallback`: the referer when it's on this host.
    pub fn redirect_back_or_to(&mut self, fallback: &str) -> Result<Response> {
        match self.request.referer().map(str::to_string) {
            Some(referer) if self.url_host_allowed(&referer) => self.redirect_to(&referer),
            _ => self.redirect_to(fallback),
        }
    }

    /// `_compute_redirect_to_location` for strings: absolute URLs pass through, paths get the
    /// request's protocol and host, path-relative URLs raise (`action_on_path_relative_redirect`).
    fn compute_location(&self, location: &str) -> Result<String> {
        let is_absolute = {
            let bytes = location.as_bytes();
            location.starts_with("//")
                || (bytes.first().is_some_and(u8::is_ascii_alphabetic)
                    && location.find(':').is_some_and(|i| {
                        location[..i]
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-+.".contains(&b))
                    }))
        };
        let url = if is_absolute {
            location.to_string()
        } else {
            if !location.is_empty() && !location.starts_with('/') && !location.starts_with('?') {
                return Err(Error::UnsafeRedirect(format!(
                    "Path relative URL redirect detected: {location:?}"
                )));
            }
            format!(
                "{}{}{location}",
                self.request.protocol(),
                self.request.host_with_port()
            )
        };
        Ok(url.replace(['\0', '\r', '\n'], ""))
    }

    /// `_url_host_allowed?`
    fn url_host_allowed(&self, url: &str) -> bool {
        match url_host(url) {
            Some(host) => host.eq_ignore_ascii_case(&self.request.host()),
            None => url.starts_with('/') && !url.starts_with("//"),
        }
    }

    /// An absolute URL for `path` on this request's host (what `*_url` helpers produce with
    /// `default_url_options` from `SetCurrentRequest`).
    pub fn url_for(&self, path: &str) -> String {
        format!(
            "{}{}{path}",
            self.request.protocol(),
            self.request.host_with_port()
        )
    }

    /// `send_file path, type:, disposition:, filename:`
    pub fn send_file(
        &mut self,
        path: impl AsRef<Path>,
        mut options: SendOptions,
    ) -> Result<Response> {
        let path = path.as_ref();
        let metadata = std::fs::metadata(path).ok().filter(|m| m.is_file());
        let Some(metadata) = metadata else {
            return Err(Error::internal(anyhow::anyhow!(
                "Cannot read file {}",
                path.display()
            )));
        };
        if options.filename.is_none() {
            options.filename = path.file_name().map(|n| n.to_string_lossy().into_owned());
        }
        let range = self.request.header("range").map(str::to_string);
        Ok(response::send(
            &options,
            range.as_deref(),
            SendBody::File(path.to_path_buf(), metadata.len()),
        ))
    }

    /// `send_data data, type:, disposition:, filename:`
    pub fn send_data(&mut self, data: impl Into<Bytes>, options: SendOptions) -> Response {
        let range = self.request.header("range").map(str::to_string);
        response::send(&options, range.as_deref(), SendBody::Bytes(data.into()))
    }

    // --- Conditional GET -----------------------------------------------------------------------

    /// `fresh_when`: sets ETag/Last-Modified and returns `Some(304)` when the request is fresh.
    pub fn fresh_when(&mut self, freshness: Freshness) -> Option<Response> {
        self.cache_control.no_store = false;
        let etagged = freshness.strong_etag.is_some()
            || freshness.etag.is_some()
            || freshness.template.is_some();
        if etagged {
            let (validator, weak) = match &freshness.strong_etag {
                Some(strong) => (Some(strong.clone()), false),
                None => (freshness.etag.clone(), true),
            };
            let etag = self.combine_etags(validator, &freshness);
            let value = if weak {
                format!("W/\"{etag}\"")
            } else {
                format!("\"{etag}\"")
            };
            self.set_header(header::ETAG, &value);
        }
        if let Some(last_modified) = freshness.last_modified {
            self.set_header(header::LAST_MODIFIED, &clock::httpdate(last_modified));
        }
        if freshness.public {
            self.cache_control.public = true;
        }
        if self.is_fresh() {
            Some(self.head(StatusCode::NOT_MODIFIED))
        } else {
            None
        }
    }

    /// `stale?`: the inverse of freshness, after setting the validators.
    pub fn stale(&mut self, freshness: Freshness) -> bool {
        self.fresh_when(freshness).is_none()
    }

    /// `[validator, *etaggers]` digested like `ActiveSupport::Digest.hexdigest(expand_cache_key(...))`.
    /// The etaggers are `ETagWithTemplateDigest` and `ETagWithFlash`.
    fn combine_etags(&mut self, validator: Option<String>, freshness: &Freshness) -> String {
        let mut parts: Vec<String> = validator.into_iter().collect();
        if let Some(template) = &freshness.template {
            parts.push(template.clone());
        }
        let flash = self.flash();
        if !flash.is_empty() {
            // WS8br2 logo uploads exercise EtagWithFlash: Cache.expand_cache_key
            // recursively expands FlashHash#to_a, retaining insertion order.
            fn expand(value: &serde_json::Value) -> String {
                match value {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(value) => value.clone(),
                    serde_json::Value::Array(values) => {
                        values.iter().map(expand).collect::<Vec<_>>().join("/")
                    }
                    serde_json::Value::Object(values) => values
                        .iter()
                        .map(|(key, value)| format!("{key}/{}", expand(value)))
                        .collect::<Vec<_>>()
                        .join("/"),
                    value => value.to_string(),
                }
            }
            parts.push(
                flash
                    .keys()
                    .map(|key| format!("{key}/{}", expand(flash.get(key).unwrap())))
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
        hex::encode(&Sha256::digest(parts.join("/"))[..16])
    }

    /// Rails `request.fresh?(response)` for controllers with an explicit ETag (WS8br2 icons).
    pub fn is_fresh(&self) -> bool {
        let header = |name| {
            self.headers
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
        };
        is_fresh(
            &self.request,
            header(header::ETAG),
            header(header::LAST_MODIFIED),
        )
    }

    /// `expires_in seconds, public:, stale_while_revalidate:, ...`
    pub fn expires_in(&mut self, seconds: u64, options: ExpiresIn) {
        let cc = &mut self.cache_control;
        cc.no_store = false;
        cc.max_age = Some(seconds);
        cc.public = options.public;
        cc.must_revalidate = options.must_revalidate;
        cc.stale_while_revalidate = options.stale_while_revalidate;
        cc.stale_if_error = options.stale_if_error;
        cc.immutable = options.immutable;
        let now = clock::httpdate(self.now());
        if !self.headers.contains_key(header::DATE) {
            self.set_header(header::DATE, &now);
        }
    }

    /// `expires_now`
    pub fn expires_now(&mut self) {
        self.cache_control = CacheControl {
            no_cache: true,
            ..CacheControl::default()
        };
    }

    /// `no_store`
    pub fn no_store(&mut self) {
        self.cache_control = CacheControl {
            no_store: true,
            ..CacheControl::default()
        };
    }

    /// Set a response header ahead of the response (`response.headers[...] = ...`).
    pub fn set_header(&mut self, name: impl TryInto<HeaderName>, value: &str) {
        let name = name
            .try_into()
            .unwrap_or_else(|_| panic!("invalid header name"));
        self.headers.insert(
            name,
            HeaderValue::from_str(value).expect("invalid header value"),
        );
    }

    /// A controller that includes `ActionController::Live` (`ActiveStorage::Streaming` does):
    /// its `make_response!` builds the response with `Live::Response.new`, which skips
    /// `ActionDispatch::Response.create` and so `config.action_dispatch.default_headers`.
    pub fn use_live_response(&mut self) {
        self.live = true;
    }

    fn default_headers(&self) -> &[(HeaderName, HeaderValue)] {
        if self.live {
            &[]
        } else {
            &self.kit.config().default_headers
        }
    }

    // --- Finishing -----------------------------------------------------------------------------

    /// Turn the action's result into the response Rails would send: halts and errors resolved,
    /// flash and session committed into cookies, cache headers, ETag and 304, HEAD bodies dropped.
    pub(crate) fn finish(mut self, result: Result<Response>) -> Response {
        let mut rescued = false;
        let mut response = match result {
            Ok(response) => response,
            Err(Error::Halt(response)) => *response,
            Err(Error::NotFound) if self.extensions.get::<RescueNotFound>().is_some() => {
                // Rescue#process_action runs outside the callback chain. Exceptions
                // unwind its after-actions, including JavaScript same-origin verification.
                rescued = true;
                if self.action_started {
                    self.head(StatusCode::NOT_FOUND)
                } else {
                    Response::new(StatusCode::NOT_FOUND).content_type(format::HTML.string)
                }
            }
            Err(error) => return self.error_response(error),
        };

        for (name, value) in self.headers.iter() {
            if !response.headers.contains_key(name) {
                response.headers.insert(name.clone(), value.clone());
            }
        }

        if !rescued && let Err(error) = self.verify_same_origin_request(&response) {
            return self.error_response(error);
        }
        self.commit_flash();

        self.apply_cache_headers(&mut response);
        for (name, value) in self.default_headers() {
            if !response.headers.contains_key(name) {
                response.headers.insert(name.clone(), value.clone());
            }
        }
        if !response.headers.contains_key(header::CONTENT_TYPE)
            && !matches!(response.status.as_u16(), 100..=199 | 204 | 205 | 304)
        {
            response.headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(response::HTML_UTF8),
            );
        }
        rack_etag(&mut response, !self.live, self.session_bound_body);
        self.conditional_get(&mut response);
        // The CSP middleware runs inside the session middleware: the nonce sees the session as
        // the action (and the flash commit) left it, before the CSRF token is stored.
        self.apply_content_security_policy(&mut response);
        let cookies_before_commit = self
            .session_cookie_overflow_response
            .as_ref()
            .map(|_| self.cookies.clone());
        if let Err(error) = self.commit_session(&mut response) {
            if matches!(error, Error::CookieOverflow(_))
                && let Some(fallback) = self.session_cookie_overflow_response.take()
            {
                self.cookies =
                    cookies_before_commit.expect("overflow handler took a cookie snapshot");
                self.reset_session();
                return self.finish(Ok(fallback.into_inner().expect("unused overflow response")));
            }
            return self.error_response(error);
        }
        response
    }

    /// `verify_same_origin_request`: a GET that renders JavaScript for a non-XHR request is a
    /// cross-origin `<script>` embed.
    fn verify_same_origin_request(&self, response: &Response) -> Result<()> {
        let javascript = response.get_header(header::CONTENT_TYPE).is_some_and(|ct| {
            ct.starts_with("text/javascript") || ct.starts_with("application/javascript")
        });
        if self.marked_for_same_origin_verification && javascript && !self.request.is_xhr() {
            return Err(Error::InvalidCrossOriginRequest);
        }
        Ok(())
    }

    /// `commit_flash`, which the controller runs as it finishes.
    fn commit_flash(&mut self) {
        if let Some(flash) = self.flash.take() {
            let has_flash_key = self.session().contains_key("flash");
            if !flash.is_empty() || has_flash_key {
                match flash.to_session_value() {
                    Some(value) => self.session().insert("flash", value),
                    None => {
                        self.session().insert("flash", serde_json::Value::Null);
                    }
                }
            }
        }
        if self.session.is_loaded()
            && self.session.contains_key("flash")
            && self.session.get("flash").is_none()
        {
            self.session.remove("flash");
        }
    }

    /// `commit_csrf_token` and `commit_session`, then the cookie jar's `write`.
    fn commit_session(&mut self, response: &mut Response) -> Result<()> {
        if let Some(token) = self.csrf_token.clone() {
            self.session().insert(csrf::SESSION_KEY, token);
        }
        let now = self.now();
        self.session.commit(&mut self.cookies, now)?;

        for cookie in self
            .cookies
            .set_cookie_headers(self.request.is_ssl(), &self.request.host())
        {
            if self.session_cookie_overflow_response.is_some()
                && cookie.len() >= crate::cookies::MAX_COOKIE_SIZE
            {
                return Err(Error::CookieOverflow(format!(
                    "session cookie header overflowed with size {} bytes",
                    cookie.len()
                )));
            }
            response.headers.append(
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie).map_err(Error::internal)?,
            );
        }
        Ok(())
    }

    /// `handle_conditional_get!` and `merge_and_normalize_cache_control!`.
    fn apply_cache_headers(&self, response: &mut Response) {
        if response.headers.contains_key(header::CACHE_CONTROL) {
            return;
        }
        let mut cache_control = self.cache_control.clone();
        if cache_control.is_empty()
            && (response.headers.contains_key(header::ETAG)
                || response.headers.contains_key(header::LAST_MODIFIED))
        {
            cache_control = CacheControl {
                max_age: Some(0),
                must_revalidate: true,
                ..CacheControl::default()
            };
        }
        if let Some(value) = cache_control.to_header() {
            response.headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_str(&value).unwrap(),
            );
        }
    }

    /// `Rack::ConditionalGet`
    fn conditional_get(&self, response: &mut Response) {
        if !matches!(self.request.method, Method::GET | Method::HEAD)
            || response.status != StatusCode::OK
        {
            return;
        }
        // Rack::ConditionalGet compares one exact ETag, unlike Rails' request.fresh?
        // used by fresh_when above (which accepts wildcard/list validators).
        let fresh = if let Some(validator) = self.request.header("if-none-match") {
            response.get_header(header::ETAG) == Some(validator)
        } else {
            is_fresh(
                &self.request,
                None,
                response.get_header(header::LAST_MODIFIED),
            )
        };
        if fresh {
            response.status = StatusCode::NOT_MODIFIED;
            response.headers.remove(header::CONTENT_TYPE);
            response.headers.remove(header::CONTENT_LENGTH);
            response.body = Body::Empty;
        }
    }

    /// What `ShowExceptions` + `PublicExceptions` render for an error raised in the action.
    fn error_response(&mut self, error: Error) -> Response {
        if error.status().is_server_error() {
            tracing::error!(error = %error, path = self.request.path(), "request failed");
        } else {
            tracing::info!(error = %error, path = self.request.path(), "request rejected");
        }
        let formats = self.formats().unwrap_or_default();
        crate::exceptions::render(
            self.kit.error_pages(),
            error.status(),
            formats.first().copied(),
            self.request.is_head(),
        )
    }
}

/// `request.fresh?(response)` with `strict_freshness` (the 8.0 default), used by
/// `fresh_when`: an ETag list or wildcard, else an If-Modified-Since date.
fn is_fresh(request: &Request, etag: Option<&str>, last_modified: Option<&str>) -> bool {
    if let Some(if_none_match) = request.header("if-none-match") {
        let Some(etag) = etag else { return false };
        if_none_match
            .split(',')
            .map(str::trim)
            .any(|v| v == etag || v == "*")
    } else if let Some(since) = request
        .header("if-modified-since")
        .and_then(clock::parse_httpdate)
    {
        last_modified
            .and_then(clock::parse_httpdate)
            .is_some_and(|last_modified| since >= last_modified)
    } else {
        false
    }
}

/// `Rack::ETag` (installed as `Rack::ETag, "no-cache"`): weak SHA-256 ETags for 200/201 bodies
/// without validators, and a default `Cache-Control`. A Live response's body is a
/// `Live::Buffer`, which doesn't respond to `to_ary`, so it's never digested: whatever such a
/// controller renders goes out with `no-cache` and no ETag.
///
/// A body holding a CSRF token or CSP nonce (`session_bound`) is unique to its request, so it isn't
/// kept as one stored gzip piece: the store would fill with pages no other request renders.
fn rack_etag(response: &mut Response, digestible: bool, session_bound: bool) {
    let mut digested = false;
    let skip = !digestible
        || response.headers.contains_key(header::ETAG)
        || response.headers.contains_key(header::LAST_MODIFIED);
    let digests = matches!(response.status.as_u16(), 200 | 201) && !skip;
    if let Body::Bytes(bytes) = &response.body {
        // A page with cached fragments splits at them. Any other page that's digested anyway is one
        // text part, so the SHA-256 it already needs also keys its stored gzip piece: a page that
        // renders the same (the sidebar, say) compresses once instead of on every request.
        let parts = if response.cached_fragments.is_empty() {
            None
        } else {
            PageParts::new(bytes, &response.cached_fragments)
        };
        let whole = digests && !session_bound;
        response.page_parts = parts
            .or_else(|| if whole { PageParts::whole(bytes) } else { None })
            .map(std::sync::Arc::new);
    }
    if digests
        && let Body::Bytes(bytes) = &response.body
        && !bytes.is_empty()
    {
        // A page of cached fragments hashes its parts' digests rather than the whole body.
        let hex = match &response.page_parts {
            Some(parts) => parts.etag(bytes),
            None => hex::encode(Sha256::digest(bytes)),
        };
        response.headers.insert(
            header::ETAG,
            HeaderValue::from_str(&format!("W/\"{}\"", &hex[..32])).unwrap(),
        );
        digested = true;
    }
    if !response.headers.contains_key(header::CACHE_CONTROL) {
        let value = if digested {
            "max-age=0, private, must-revalidate"
        } else {
            "no-cache"
        };
        response
            .headers
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
}

/// The host of an absolute or protocol-relative URL, `None` for paths.
fn url_host(url: &str) -> Option<String> {
    let rest = if let Some(rest) = url.strip_prefix("//") {
        rest
    } else {
        let (scheme, rest) = url.split_once("://")?;
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        {
            return None;
        }
        rest
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        format!("[{}]", v6.split(']').next().unwrap_or(""))
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    Some(host)
}
