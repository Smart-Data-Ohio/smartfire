//! How much of each request's body to read, chosen before the kit parses any of it (it looks for
//! a form's `_method` before routing). A request gets the kit's `DEFAULT_BODY_LIMIT` unless its
//! route takes more *and* it carries a credential that route accepts; the route still
//! authenticates it in full. The routes that take more, and their limits, are in
//! `docs/uploads.md`.

use axum::extract::{Request, State};
use axum::http::{Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use campfire_db::models::workspace_invite::{InviteState, WorkspaceInvite};
use campfire_db::models::{agent_access, channel_webhook::ChannelWebhook};
use campfire_db::{Account, Session, Timestamp, User};
use campfire_kit::body::{
    DEFAULT_BODY_LIMIT, MAX_BUFFERED_BODY, MultipartFileLimits, RequestBodyLimit, UnparsedForm,
};
use campfire_kit::{CookieJar, Kit, StatusCode};
use campfire_mail::config::RelayAuth;
use campfire_runtime::{active_storage, concerns};

use crate::app::App;
use crate::controllers::users::{JoinCode, try_join_code};
use crate::integrations::github::webhooks as github_webhooks;

pub(crate) async fn set_body_limits(
    State(kit): State<Kit>,
    mut request: Request,
    next: Next,
) -> Response {
    let head = Head::new(&kit, &request);
    let limits = match head.limits().await {
        Ok(limits) => limits,
        Err(error) => {
            tracing::error!(%error, "choosing a request's body limit");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if let Some(files) = limits.files {
        request.extensions_mut().insert(files);
    }
    if let Some(body) = limits.body {
        request.extensions_mut().insert(RequestBodyLimit(body));
    }
    if limits.unparsed {
        request.extensions_mut().insert(UnparsedForm);
    }
    next.run(request).await
}

#[derive(Default)]
struct Limits {
    /// `None` keeps the default.
    body: Option<usize>,
    files: Option<MultipartFileLimits>,
    /// Whether the route authenticates the body itself, so not even a form may be parsed first.
    unparsed: bool,
}

/// The parts of a request the limits depend on.
struct Head {
    kit: Kit,
    app: App,
    /// `None` when the proxy headers contradict each other; the route refuses the request.
    remote_ip: Option<String>,
    method: Method,
    path: String,
    /// Whether the body is declared to fit [`DEFAULT_BODY_LIMIT`].
    fits_default: bool,
    multipart: bool,
    authorization: Option<String>,
    session_token: Option<String>,
    github_signature: Option<String>,
    github_delivery_id: Option<String>,
}

type Result<T> = campfire_kit::Result<T>;

impl Head {
    fn new(kit: &Kit, request: &Request) -> Self {
        let header = |name: &str| {
            request
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let media = campfire_kit::request::media_type(header("content-type").as_deref());
        let cookies = CookieJar::from_headers(
            request
                .headers()
                .get_all(header::COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok()),
            kit.crypto().clone(),
            kit.clock().clone(),
        );
        Self {
            kit: kit.clone(),
            app: kit.state::<App>().clone(),
            remote_ip: kit.remote_ip(request.headers(), request.extensions()).ok(),
            method: request.method().clone(),
            path: request.uri().path().to_owned(),
            fits_default: header("transfer-encoding").is_none()
                && header("content-length")
                    .and_then(|length| length.parse::<usize>().ok())
                    .is_some_and(|length| length <= DEFAULT_BODY_LIMIT),
            multipart: matches!(
                media.as_deref(),
                Some("multipart/form-data" | "multipart/related" | "multipart/mixed")
            ),
            authorization: header("authorization"),
            session_token: cookies.signed("session_token"),
            github_signature: header("x-hub-signature-256"),
            github_delivery_id: header("x-github-delivery"),
        }
    }

    async fn limits(&self) -> Result<Limits> {
        if !matches!(self.method, Method::POST | Method::PUT | Method::PATCH) {
            return Ok(Limits::default());
        }
        if let Some(token) = self.path.strip_prefix("/rails/active_storage/disk/") {
            return Ok(Limits {
                body: self.direct_upload(token),
                ..Limits::default()
            });
        }
        // The two routes that read the body themselves; another spelling, such as one with a
        // trailing slash, has its body parsed like any other request's.
        if let Some(format) = self.path.strip_prefix("/github/webhooks")
            && (format.is_empty()
                || format.starts_with('.') && format.len() > 1 && !format.contains('/'))
        {
            return Ok(Limits {
                body: self.github_delivery(),
                unparsed: true,
                ..Limits::default()
            });
        }
        if !self.multipart {
            return Ok(Limits {
                body: self.payload().await?,
                ..Limits::default()
            });
        }
        let file = active_storage::upload_limit_bytes(&self.app).await? as u64;
        Ok(Limits {
            body: self.files().await?.map(|count| {
                usize::try_from(file.saturating_mul(count))
                    .unwrap_or(usize::MAX)
                    .saturating_add(DEFAULT_BODY_LIMIT)
            }),
            files: Some(MultipartFileLimits {
                default: Some(file),
                fields: vec![("workspace_icon[image]".into(), 256 * 1024)],
            }),
            unparsed: false,
        })
    }

    /// The length a direct upload's token was signed for.
    fn direct_upload(&self, token: &str) -> Option<usize> {
        if self.method != Method::POST {
            // The PUT action checks its own token before reading the body.
            return None;
        }
        let token = decode(token.split('.').next().unwrap_or(""));
        let storage = &self.app.storage;
        campfire_storage::disk::decode_verified_token(
            &*storage.verifier,
            &token,
            self.app.clock.now(),
        )
        .and_then(|token| usize::try_from(token.content_length).ok())
    }

    /// The largest payload GitHub delivers, if the headers could authenticate it.
    fn github_delivery(&self) -> Option<usize> {
        let signed = self.method == Method::POST
            && self.app.config.github_webhook_secret.is_some()
            && github_webhooks::well_formed(
                self.github_signature.as_deref(),
                self.github_delivery_id.as_deref().unwrap_or(""),
            );
        signed.then_some(github_webhooks::MAX_PAYLOAD_BYTES)
    }

    /// The limit for a body that isn't a form with files, if it may pass the default.
    async fn payload(&self) -> Result<Option<usize>> {
        if self.method != Method::POST {
            return Ok(None);
        }
        let path = self.path.as_str();
        if matches!(
            path,
            "/api/v1/admin/templates/preview" | "/api/v1/admin/templates/import"
        ) {
            // Leave room for the endpoint to explain its own, smaller limit.
            let limit = campfire_api::templates::REQUEST_LIMIT + DEFAULT_BODY_LIMIT;
            return Ok(self
                .session_user()
                .await?
                .is_some_and(|user| user.is_administrator())
                .then_some(limit));
        }
        if self.endpoint(&Method::POST).is_some_and(|(endpoint, _)| {
            endpoint == "action_mailbox/ingresses/relay/inbound_emails#create"
        }) {
            let relay = campfire_mail::config::relay_auth(
                &self.app.mail.config,
                self.authorization.as_deref(),
            );
            return Ok((relay == RelayAuth::Accepted).then_some(MAX_BUFFERED_BODY));
        }
        Ok(None)
    }

    /// How many files of the workspace's largest size the form may carry, if it may pass the
    /// default.
    async fn files(&self) -> Result<Option<u64>> {
        let allowed = |allowed: bool, count: u64| allowed.then_some(count);
        if self.method == Method::POST {
            let segments: Vec<&str> = self.path.split('/').skip(1).collect();
            match segments[..] {
                ["api", "webhooks", id, token] => {
                    let count = campfire_api::webhooks::FILE_COUNT_LIMIT as u64;
                    return Ok(allowed(self.webhook(id, token).await?, count));
                }
                ["api", "v1", "join", code] => {
                    return Ok(allowed(self.join_code(code).await?, 1));
                }
                ["api", "v1", "invite", token] => {
                    return Ok(allowed(self.invite(token).await?, 1));
                }
                ["api", "v1", "first_run"] => {
                    return Ok(allowed(self.first_run().await?, 1));
                }
                _ => {}
            }
        }
        // A POST may stand for a PATCH (`_method`), which is in the body.
        let Some((endpoint, params)) = self
            .endpoint(&self.method)
            .or_else(|| self.endpoint(&Method::PATCH))
        else {
            return Ok(None);
        };
        let member = match endpoint {
            "messages/by_bots#create" | "messages/by_bots#update" => {
                self.session_user().await?.is_some()
                    || self.agent().await?
                    || self
                        .bot(
                            params.str("bot_key").unwrap_or(""),
                            params.str("room_id").unwrap_or(""),
                        )
                        .await?
            }
            "agents/messages#create" => self.agent().await?,
            _ => false,
        };
        Ok(allowed(member, 1))
    }

    fn endpoint(&self, method: &Method) -> Option<(&'static str, campfire_kit::ParamMap)> {
        let path = crate::controllers::normalize_path(&self.path);
        crate::controllers::recognize(method, &path)
            .ok()
            .flatten()
            .map(|(route, params)| (route.endpoint, params))
    }

    async fn session_user(&self) -> Result<Option<User>> {
        let Some(token) = self.session_token.clone() else {
            return Ok(None);
        };
        let timeout = self.app.config.admin_session_idle_timeout;
        let now = self.now();
        self.read(move |conn| {
            let Some(session) = Session::find_by_token(conn, &token)? else {
                return Ok(None);
            };
            Ok(User::find_by_id(conn, session.user_id)?
                .filter(|user| !concerns::session_expired(&session, user, timeout, now)))
        })
        .await
    }

    async fn agent(&self) -> Result<bool> {
        let Some(secret) =
            concerns::agent_bearer_secret(self.authorization.as_deref()).map(str::to_owned)
        else {
            return Ok(false);
        };
        let app_url = self.app.db.env().default_url_origin.clone();
        let now = self.now();
        self.read(move |conn| {
            Ok(agent_access::verify_identity(conn, &secret, now, &app_url)?.is_some())
        })
        .await
    }

    /// A bot key, or a webhook's reply token for this room.
    async fn bot(&self, key: &str, room_id: &str) -> Result<bool> {
        let (key, room_id) = (key.trim().to_owned(), room_id.to_owned());
        let (secrets, now) = (self.app.secrets.clone(), self.app.clock.now());
        self.read(move |conn| {
            Ok(User::authenticate_bot(conn, &key)?.is_some()
                || concerns::authenticate_bot_reply_token(conn, &secrets, &key, &room_id, now)?
                    .is_some())
        })
        .await
    }

    async fn webhook(&self, id: &str, token: &str) -> Result<bool> {
        let digest = ChannelWebhook::digest(&decode(token));
        let id = decode(id).parse::<i64>().ok();
        self.read(move |conn| {
            Ok(ChannelWebhook::find_by_token_digest(conn, &digest)?
                .is_some_and(|hook| Some(hook.id) == id))
        })
        .await
    }

    /// A larger limit shows that the code is right, so this counts as a try at it. A form that
    /// fits the default needs no larger limit, and only the route checks its code.
    async fn join_code(&self, code: &str) -> Result<bool> {
        let Some(address) = self.remote_ip.as_deref().filter(|_| !self.fits_default) else {
            return Ok(false);
        };
        let tried = try_join_code(&self.kit, address, Some(&decode(code))).await?;
        Ok(matches!(tried, JoinCode::Valid(_)))
    }

    async fn invite(&self, token: &str) -> Result<bool> {
        let (token, now) = (decode(token), self.now());
        self.read(move |conn| {
            Ok(WorkspaceInvite::find_by_token(conn, &token)?
                .is_some_and(|invite| invite.state(now) == InviteState::Active))
        })
        .await
    }

    async fn first_run(&self) -> Result<bool> {
        self.read(|conn| Ok(Account::count(conn)? == 0)).await
    }

    fn now(&self) -> Timestamp {
        Timestamp::from_jiff(self.app.clock.now())
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&campfire_db::Connection) -> campfire_db::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.app
            .db
            .read(read)
            .await
            .map_err(campfire_kit::Error::internal)
    }
}

fn decode(segment: &str) -> String {
    percent_encoding::percent_decode_str(segment)
        .decode_utf8_lossy()
        .into_owned()
}
