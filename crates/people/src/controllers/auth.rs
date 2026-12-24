//! Response rendering for the shared retained and JSON sign-in operations.
use campfire_api_types::{AuthResponse, ChallengeMethod, ChallengeState};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use serde::{Serialize, de::DeserializeOwned};

use super::sessions::PushRelease;
use crate::concerns::{self, Before, MatchedRoute};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResponseMode {
    Html,
    Json,
}

#[derive(Clone)]
struct JsonBody(Vec<u8>);

/// Direct JSON routes and public SPA shells run the retained action's callback policy.
pub async fn before_actions(
    c: &mut Ctx,
    endpoint: &'static str,
    before: Before,
    mode: ResponseMode,
) -> Result<()> {
    c.set_current(MatchedRoute { endpoint });
    if mode == ResponseMode::Json && !c.request.is_get() && !c.request.is_head() {
        let bytes = c.read_body(16 * 1024).await.to_vec();
        // Expose the Rails body token to the ordinary CSRF verifier. Defer DTO errors to the
        // operation so malformed submissions still reach its retained rate-limit callback.
        if let Ok(body) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(token) = body.get(campfire_kit::csrf::PARAM).and_then(|v| v.as_str())
        {
            c.params.insert(
                campfire_kit::csrf::PARAM,
                campfire_kit::Param::Str(token.into()),
            );
            c.params.merge(&c.query_params);
            c.params.merge(&c.path_params);
        }
        c.set_current(JsonBody(bytes));
    }
    concerns::before_actions(c, before).await
}

pub fn challenge_state() -> ChallengeState {
    ChallengeState {
        methods: vec![ChallengeMethod::Totp, ChallengeMethod::RecoveryCode],
        remember_device: true,
    }
}

pub fn json(c: &mut Ctx, status: StatusCode, value: &impl Serialize) -> Result {
    c.no_store();
    let body = serde_json::to_string(value).map_err(Error::internal)?;
    Ok(c.render_as(status, "application/json; charset=utf-8", body))
}

pub fn field_error(c: &mut Ctx, status: StatusCode, field: &str, message: &str) -> Result {
    json(
        c,
        status,
        &AuthResponse::Error {
            field_errors: [(field.into(), vec![message.into()])].into(),
        },
    )
}

/// Before-actions may halt with a retained redirect or an empty refusal, before an operation.
pub fn complete(c: &mut Ctx, result: Result) -> Result {
    match result {
        Err(Error::Halt(response)) => {
            if let Some(location) = response.get_header("location") {
                return json(
                    c,
                    StatusCode::OK,
                    &AuthResponse::Navigate {
                        location: location.into(),
                        push_subscription_removed: None,
                        push_subscription_owner_id: None,
                    },
                );
            }
            if matches!(response.body, campfire_kit::response::Body::Empty) {
                return json(
                    c,
                    response.status,
                    &AuthResponse::Error {
                        field_errors: Default::default(),
                    },
                );
            }
            Ok(*response)
        }
        result => result,
    }
}

pub async fn body<T: DeserializeOwned>(c: &mut Ctx) -> Result<T> {
    let bytes = match c.take_current::<JsonBody>() {
        Some(body) => body.0,
        None => c.read_body(16 * 1024).await.to_vec(),
    };
    decode(c, &bytes)
}

/// A request DTO from JSON the body carried in another form (a multipart field), refused as
/// [`body`] refuses an unreadable one.
pub fn decode<T: DeserializeOwned>(c: &mut Ctx, bytes: &[u8]) -> Result<T> {
    match serde_json::from_slice(bytes) {
        Ok(body) => Ok(body),
        Err(_) => campfire_kit::halt(field_error(
            c,
            StatusCode::UNPROCESSABLE_ENTITY,
            "base",
            "The request body isn't valid.",
        )?),
    }
}

/// [`body`], with an absent (empty) body read as `T::default()`.
pub async fn body_or_default<T: DeserializeOwned + Default>(c: &mut Ctx) -> Result<T> {
    let bytes = match c.take_current::<JsonBody>() {
        Some(body) => body.0,
        None => c.read_body(16 * 1024).await.to_vec(),
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    c.set_current(JsonBody(bytes));
    body(c).await
}

impl ResponseMode {
    pub fn navigate(self, c: &mut Ctx, location: &str) -> Result {
        self.redirect(c, location, false, PushRelease::NotNamed)
    }

    /// [`Self::navigate`] after signing out, saying whether this browser's push subscription
    /// was removed with the session, and whose it was (nothing when the sign-out named none).
    pub fn signed_out(self, c: &mut Ctx, location: &str, push: PushRelease) -> Result {
        self.redirect(c, location, false, push)
    }

    pub fn signed_in(self, c: &mut Ctx, location: &str) -> Result {
        self.redirect(c, location, true, PushRelease::NotNamed)
    }

    fn redirect(self, c: &mut Ctx, location: &str, signed_in: bool, push: PushRelease) -> Result {
        // Validate with the retained redirect implementation before exposing a navigation URL.
        let redirect = c.redirect_to(location)?;
        if self == Self::Html {
            return Ok(redirect);
        }
        let location = redirect
            .get_header("location")
            .expect("redirect location")
            .to_owned();
        let response = if signed_in {
            AuthResponse::SignedIn { location }
        } else {
            let (push_subscription_removed, push_subscription_owner_id) = match push {
                PushRelease::NotNamed => (None, None),
                PushRelease::NotFound => (Some(false), None),
                PushRelease::Removed { owner_id } => (Some(true), Some(owner_id)),
            };
            AuthResponse::Navigate {
                location,
                push_subscription_removed,
                push_subscription_owner_id,
            }
        };
        json(c, StatusCode::OK, &response)
    }

    /// A refused save: each attribute's messages, as sentences, on its request field.
    pub fn invalid(self, c: &mut Ctx, errors: &campfire_db::Errors) -> Result {
        if self == Self::Html {
            return Ok(c.head(StatusCode::UNPROCESSABLE_ENTITY));
        }
        let mut field_errors: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for ((attribute, _), message) in errors.0.iter().zip(errors.full_messages()) {
            let field = if *attribute == "email_address" {
                "emailAddress"
            } else {
                attribute
            };
            field_errors.entry(field.into()).or_default().push(message);
        }
        json(
            c,
            StatusCode::UNPROCESSABLE_ENTITY,
            &AuthResponse::Error {
                field_errors: field_errors.into_iter().collect(),
            },
        )
    }

    pub fn challenge(self, c: &mut Ctx) -> Result {
        if self == Self::Html {
            return c.redirect_to(&c.url_for("/app/two_factor/challenge"));
        }
        json(
            c,
            StatusCode::OK,
            &AuthResponse::SecondFactorRequired {
                challenge: challenge_state(),
            },
        )
    }
}
