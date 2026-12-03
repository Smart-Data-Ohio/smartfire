//! The sign-in and step-up state our Rails app keeps in the cookie session, read and written the
//! way it does so a session carries over between the apps in both directions:
//!
//! - the pending second factor (`Authentication`, app/controllers/concerns/authentication.rb):
//!   `two_factor_pending_user_id`, `two_factor_pending_expires_at` (epoch seconds) and
//!   `two_factor_pending_method`, and, from a password sign-in, `two_factor_pending_password`
//!   (Smartfire's proof of the checked password and the matched secondary address, if any);
//! - sudo mode (`SudoMode`, app/controllers/concerns/sudo_mode.rb): `sudo_verified_at` (epoch
//!   seconds) and the stashed `sudo_pending_request`;
//! - Google step-up (`TwoFactorReauthentication`): `two_factor_reauthenticated_at`;
//! - `return_to_after_authenticating`.
//!
//! These work on the session alone, with the time passed in; the database lookups that go with
//! them (the pending user must still be active) are the caller's.

// The plumbing the two-step sign-in and sudo screens build on; parts are unused until they land.
#![allow(dead_code)]

use campfire_kit::{Param, ParamMap, Session};
use jiff::{SignedDuration, Timestamp};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::LazyLock;

use super::ruby_to_i;
use crate::authentication::PasswordSignInProof;

pub const TWO_FACTOR_PENDING_USER_KEY: &str = "two_factor_pending_user_id";
pub const TWO_FACTOR_PENDING_EXPIRY_KEY: &str = "two_factor_pending_expires_at";
pub const TWO_FACTOR_PENDING_METHOD_KEY: &str = "two_factor_pending_method";
pub const TWO_FACTOR_PENDING_PASSWORD_KEY: &str = "two_factor_pending_password";
/// `TWO_FACTOR_PENDING_TTL = 10.minutes`
pub const TWO_FACTOR_PENDING_TTL: SignedDuration = SignedDuration::from_mins(10);

/// `SudoMode::VERIFIED_SESSION_KEY`
pub const SUDO_VERIFIED_KEY: &str = "sudo_verified_at";
pub const SUDO_VERIFIED_SESSION_KEY: &str = "sudo_verified_session_id";
pub const GOOGLE_OAUTH_STATE_KEY: &str = "google_oauth_state";
/// The database session whose credentialed sign-in (password or Google) still owes its post-login
/// sudo window until mandatory two-step enrollment finishes. Transfer sign-ins never set it.
pub const POST_ENROLLMENT_SUDO_SESSION_KEY: &str = "post_enrollment_sudo_session_id";
/// `SudoMode::PENDING_SESSION_KEY`
pub const SUDO_PENDING_KEY: &str = "sudo_pending_request";
/// The SPA's Google confirmation this session finished: its attempt id, who confirmed, when, and the
/// pending request it consumed. No Rails counterpart; the retained page never sets it.
pub const SUDO_ATTEMPT_KEY: &str = "sudo_google_attempt";
/// How long a finished attempt answers its continuation (inside `SUDO_TIMEOUT`).
pub const SUDO_ATTEMPT_TTL: SignedDuration = SignedDuration::from_mins(10);
/// `SudoMode::SUDO_TIMEOUT = 15.minutes`
pub const SUDO_TIMEOUT: SignedDuration = SignedDuration::from_mins(15);
/// `SudoMode::MAX_STORED_PARAMS_BYTES`
pub const MAX_STORED_PARAMS_BYTES: usize = 2048;

/// `TwoFactorReauthentication::REAUTH_SESSION_KEY`
pub const REAUTH_KEY: &str = "two_factor_reauthenticated_at";
/// Who finished the Google step-up, and in which database session. No Rails counterpart.
pub const REAUTH_USER_KEY: &str = "two_factor_reauthenticated_user_id";
pub const REAUTH_SESSION_KEY: &str = "two_factor_reauthenticated_session_id";
/// The step-up's single-use token, which the protected write spends in its own transaction
/// (`Tx::spend_confirmation`). No Rails counterpart.
pub const REAUTH_TOKEN_KEY: &str = "two_factor_reauthentication_token";
/// `TwoFactorReauthentication::REAUTH_TTL = 10.minutes`
pub const REAUTH_TTL: SignedDuration = SignedDuration::from_mins(10);

pub const RETURN_TO_KEY: &str = "return_to_after_authenticating";

// --- Pending second factor ---------------------------------------------------------------------

/// `stash_two_factor_pending(user, method)`
pub fn stash_two_factor_pending(session: &mut Session, user_id: i64, method: &str, now: Timestamp) {
    session.insert(TWO_FACTOR_PENDING_USER_KEY, user_id);
    session.insert(
        TWO_FACTOR_PENDING_EXPIRY_KEY,
        (now + TWO_FACTOR_PENDING_TTL).as_second(),
    );
    session.insert(TWO_FACTOR_PENDING_METHOD_KEY, method);
}

/// A password sign-in's proof of the password it checked, kept with its pending second factor;
/// `None` for a sign-in by another method.
pub fn stash_two_factor_pending_password(
    session: &mut Session,
    proof: Option<PasswordSignInProof>,
) {
    match proof {
        Some(proof) => session.insert(TWO_FACTOR_PENDING_PASSWORD_KEY, json!(proof)),
        None => {
            session.remove(TWO_FACTOR_PENDING_PASSWORD_KEY);
        }
    }
}

/// The pending password sign-in's proof, if it has one.
pub fn two_factor_pending_password(session: &Session) -> Option<PasswordSignInProof> {
    serde_json::from_value(session.get(TWO_FACTOR_PENDING_PASSWORD_KEY)?.clone()).ok()
}

/// `two_factor_pending_user` up to its `User.active.find_by(id:)`: the id to look up, or `None`
/// when nothing is pending or it expired.
pub fn two_factor_pending_user_id(session: &Session, now: Timestamp) -> Option<i64> {
    let user_id = session
        .get(TWO_FACTOR_PENDING_USER_KEY)
        .filter(|value| !blank(value))?;
    let expires_at = session
        .get(TWO_FACTOR_PENDING_EXPIRY_KEY)
        .filter(|value| !blank(value))?;
    if to_i(expires_at) < now.as_second() {
        return None;
    }
    // `find_by(id:)` casts the stored value like an integer column.
    match user_id {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(string) => super::cast_integer(string),
        _ => None,
    }
}

/// `two_factor_pending_method`: `session[KEY].to_s.presence || "unknown"`
pub fn two_factor_pending_method(session: &Session) -> String {
    let method = session
        .get(TWO_FACTOR_PENDING_METHOD_KEY)
        .map(to_s)
        .unwrap_or_default();
    if method.trim().is_empty() {
        "unknown".into()
    } else {
        method
    }
}

/// `clear_two_factor_pending!`
pub fn clear_two_factor_pending(session: &mut Session) {
    for key in [
        TWO_FACTOR_PENDING_USER_KEY,
        TWO_FACTOR_PENDING_EXPIRY_KEY,
        TWO_FACTOR_PENDING_METHOD_KEY,
        TWO_FACTOR_PENDING_PASSWORD_KEY,
    ] {
        session.remove(key);
    }
}

// --- Sudo mode ---------------------------------------------------------------------------------

/// `sudo_verified?`: an Integer `sudo_verified_at` less than `SUDO_TIMEOUT` ago.
pub fn sudo_verified(session: &Session, now: Timestamp) -> bool {
    let Some(verified_at) = session.get(SUDO_VERIFIED_KEY).and_then(Value::as_i64) else {
        return false;
    };
    Timestamp::from_second(verified_at).is_ok_and(|verified_at| verified_at > now - SUDO_TIMEOUT)
}

/// `sudo_verified?` bound to the authenticated database session.
pub fn sudo_verified_for_session(
    session: &Session,
    current_session_id: Option<i64>,
    now: Timestamp,
) -> bool {
    let Some(current_session_id) = current_session_id else {
        return false;
    };
    sudo_verified(session, now)
        && session
            .get(SUDO_VERIFIED_SESSION_KEY)
            .and_then(Value::as_i64)
            == Some(current_session_id)
}

/// `mark_sudo_verified!`
pub fn mark_sudo_verified(session: &mut Session, now: Timestamp) {
    session.insert(SUDO_VERIFIED_KEY, now.as_second());
}

/// `mark_sudo_verified!` bound to the authenticated database session.
pub fn mark_sudo_verified_for_session(session: &mut Session, session_id: i64, now: Timestamp) {
    mark_sudo_verified(session, now);
    session.insert(SUDO_VERIFIED_SESSION_KEY, session_id);
}

/// A credentialed sign-in into `session_id` that must finish two-step enrollment first: the
/// enrollment grants the post-login sudo window the sign-in held back.
pub fn defer_sudo_until_enrollment(session: &mut Session, session_id: i64, now: Timestamp) {
    session.insert(
        POST_ENROLLMENT_SUDO_SESSION_KEY,
        json!({ "session_id": session_id, "at": now.as_second() }),
    );
}

/// Takes the deferred post-login sudo, if it belongs to `session_id` and the sign-in was within
/// [`SUDO_TIMEOUT`]: an enrollment finished long after an abandoned sign-in grants no sudo.
pub fn take_deferred_sudo(session: &mut Session, session_id: i64, now: Timestamp) -> bool {
    session
        .remove(POST_ENROLLMENT_SUDO_SESSION_KEY)
        .is_some_and(|value| {
            value["session_id"].as_i64() == Some(session_id)
                && value["at"]
                    .as_i64()
                    .is_some_and(|at| at > (now - SUDO_TIMEOUT).as_second())
        })
}

/// What `store_sudo_pending_request` stashes: the request to continue once confirmed.
#[derive(Debug, Clone, PartialEq)]
pub struct SudoPendingRequest {
    /// `request.request_method`
    pub method: String,
    /// `request.fullpath`
    pub path: String,
    /// [`sudo_storable_params`]
    pub params: Option<Value>,
    /// [`sudo_origin_path`]
    pub origin: String,
}

/// `store_sudo_pending_request`
pub fn store_sudo_pending_request(session: &mut Session, request: SudoPendingRequest) {
    let value = json!({ "method": request.method, "path": request.path, "params": request.params, "origin": request.origin });
    session.insert(SUDO_PENDING_KEY, value);
}

/// `SudoMode::SECRET_PARAM_PATTERN`
static SECRET_PARAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)passw|passwd|pwd|secret|token|api[-_]?key|_key\z|credential|authorization|cookie|session|join[-_]?code|webhook_url|access_token").unwrap()
});

/// `sudo_storable_params`: a POST, PATCH, PUT or DELETE's body params (`request_parameters`)
/// without `controller`, `action` and `authenticity_token`, if they're all scalars (no uploads),
/// none has a secret-looking key, and they encode to at most [`MAX_STORED_PARAMS_BYTES`].
pub fn sudo_storable_params(method: &str, request_parameters: &ParamMap) -> Option<Value> {
    if !matches!(method, "POST" | "PATCH" | "PUT" | "DELETE") {
        return None;
    }
    let mut filtered = request_parameters.clone();
    for key in ["controller", "action", "authenticity_token"] {
        filtered.remove(key);
    }
    let filtered = Param::Hash(filtered);
    if !scalar_params(&filtered, 0) {
        return None;
    }
    let json = filtered.to_json();
    (rails_param_json_bytesize(&filtered) <= MAX_STORED_PARAMS_BYTES).then_some(json)
}

/// `sudo_scalar_params?`: hashes with no secret keys, arrays, and scalars, at most four deep.
fn scalar_params(value: &Param, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    match value {
        Param::Hash(map) => map
            .iter()
            .all(|(key, value)| !SECRET_PARAM.is_match(key) && scalar_params(value, depth + 1)),
        Param::Array(values) => values.iter().all(|value| scalar_params(value, depth + 1)),
        Param::File(_) => false,
        _ => true,
    }
}

/// `to_json.bytesize`: `ActiveSupport::JSON` escapes `<`, `>` and `&` as `\u00XX` (six bytes).
fn active_support_json_bytesize(value: &Value) -> usize {
    let json = serde_json::to_string(value).expect("a Value serializes");
    json.len()
        + json
            .bytes()
            .filter(|byte| matches!(byte, b'<' | b'>' | b'&'))
            .count()
            * 5
}

/// Scoped exact Integers are stored as digit strings because serde's ordinary
/// Value cannot hold Bignum. Rails counts their raw JSON digits at this boundary.
fn rails_param_json_bytesize(value: &Param) -> usize {
    match value {
        Param::BigInteger(digits) => digits.len(),
        Param::Number(number) => rails_compat::numbers::number_to_s(number).len(),
        Param::Array(values) => {
            2 + values.len().saturating_sub(1)
                + values.iter().map(rails_param_json_bytesize).sum::<usize>()
        }
        Param::Hash(values) => {
            2 + values.len().saturating_sub(1)
                + values
                    .iter()
                    .map(|(key, value)| {
                        active_support_json_bytesize(&Value::String(key.clone()))
                            + 1
                            + rails_param_json_bytesize(value)
                    })
                    .sum::<usize>()
        }
        _ => active_support_json_bytesize(&value.to_json()),
    }
}

/// `sudo_origin_path`: the referrer's path when it's on this host, else the root.
pub fn sudo_origin_path(referer: Option<&str>, host: &str, root_path: &str) -> String {
    let Some(referer) = referer.filter(|referer| !referer.trim().is_empty()) else {
        return root_path.into();
    };
    match crate::security::ruby_uri::parse(referer) {
        Some(uri) if uri.host.as_deref() == Some(host) => {
            if uri.path.is_empty() {
                root_path.into()
            } else {
                uri.path
            }
        }
        _ => root_path.into(),
    }
}

/// Where `continue_after_sudo!` goes once confirmed.
#[derive(Debug, Clone, PartialEq)]
pub enum SudoContinuation {
    /// A stashed GET: `redirect_to path`.
    Redirect(String),
    /// A stashed non-GET with replayable params: `render "sudos/continue"`.
    Replay {
        method: String,
        path: String,
        params: Value,
    },
    /// Nothing safe to continue: `redirect_to origin.presence || root_path`.
    Origin(String),
}

/// `continue_after_sudo!` without the response: takes the stashed request out of the session.
pub fn continue_after_sudo(session: &mut Session, root_path: &str) -> SudoContinuation {
    let pending = match session.remove(SUDO_PENDING_KEY) {
        Some(Value::Object(pending)) => pending,
        _ => Map::new(),
    };
    let path = pending.get("path").map(to_s).unwrap_or_default();
    let path = (path.starts_with('/') && !path.starts_with("//")).then_some(path);
    let params = pending
        .get("params")
        .filter(|params| !matches!(params, Value::Null | Value::Bool(false)));
    match (path, params) {
        (Some(path), _)
            if pending
                .get("method")
                .map(to_s)
                .unwrap_or_default()
                .to_uppercase()
                == "GET" =>
        {
            SudoContinuation::Redirect(path)
        }
        (Some(path), Some(params)) => SudoContinuation::Replay {
            method: pending
                .get("method")
                .map(to_s)
                .unwrap_or_default()
                .to_lowercase(),
            path,
            params: params.clone(),
        },
        _ => {
            let origin = pending
                .get("origin")
                .map(to_s)
                .filter(|origin| !origin.trim().is_empty());
            SudoContinuation::Origin(origin.unwrap_or_else(|| root_path.into()))
        }
    }
}

// --- Google step-up ----------------------------------------------------------------------------

/// `session[REAUTH_SESSION_KEY] = Time.current.to_i` (Sessions::GoogleController#callback).
pub fn mark_reauthenticated(session: &mut Session, now: Timestamp) {
    session.insert(REAUTH_KEY, now.as_second());
}

/// `consume_google_reauthentication!`: single use, and good for [`REAUTH_TTL`].
pub fn consume_google_reauthentication(session: &mut Session, now: Timestamp) -> bool {
    let Some(confirmed_at) = session.remove(REAUTH_KEY) else {
        return false;
    };
    !blank(&confirmed_at) && to_i(&confirmed_at) > (now - REAUTH_TTL).as_second()
}

/// [`mark_reauthenticated`] for `user_id` in the database session `session_id`, with a fresh
/// single-use token. The caller issues the returned confirmation to the database
/// (`Database::issue_confirmation`); a token it never issued spends nothing.
pub fn mark_reauthenticated_for(
    session: &mut Session,
    user_id: i64,
    session_id: i64,
    now: Timestamp,
) -> GoogleReauthentication {
    mark_reauthenticated(session, now);
    session.insert(REAUTH_USER_KEY, user_id);
    session.insert(REAUTH_SESSION_KEY, session_id);
    let token: String = rand::random::<[u8; 16]>()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    session.insert(REAUTH_TOKEN_KEY, token.clone());
    GoogleReauthentication {
        token,
        expires_at: now + REAUTH_TTL,
    }
}

/// A Google step-up: its token, good until `expires_at`. Taken from the session, the session's
/// copy is gone, but other requests carrying the same cookie still hold theirs, so the protected
/// write must also spend the token in its transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct GoogleReauthentication {
    pub token: String,
    pub expires_at: Timestamp,
}

/// [`consume_google_reauthentication`] that holds only for the member and database session that
/// finished it, and carries its single-use token. A missing token or a missing or different
/// binding fails closed, and the step-up is taken from the session either way.
pub fn consume_google_reauthentication_for(
    session: &mut Session,
    user_id: i64,
    session_id: Option<i64>,
    now: Timestamp,
) -> Option<GoogleReauthentication> {
    let bound_user = session.remove(REAUTH_USER_KEY).and_then(|v| v.as_i64());
    let bound_session = session.remove(REAUTH_SESSION_KEY).and_then(|v| v.as_i64());
    let token = session
        .remove(REAUTH_TOKEN_KEY)
        .filter(|v| !blank(v))
        .and_then(|v| v.as_str().map(str::to_owned));
    let confirmed_at = session.get(REAUTH_KEY).map(to_i);
    let fresh = consume_google_reauthentication(session, now);
    let bound = session_id.is_some() && bound_user == Some(user_id) && bound_session == session_id;
    let (true, true, Some(token), Some(confirmed_at)) = (fresh, bound, token, confirmed_at) else {
        return None;
    };
    Some(GoogleReauthentication {
        token,
        expires_at: Timestamp::from_second(confirmed_at).ok()? + REAUTH_TTL,
    })
}

// --- Starting a session ------------------------------------------------------------------------

/// What `start_new_session_for` drops first: a different member signing in on this browser must
/// not inherit the previous one's confirmations. The SPA's Google confirmation in flight goes too
/// (its flow is bound to the session that started it); the retained page's flow stays, as in Rails.
pub fn clear_confirmations(session: &mut Session) {
    for key in [
        SUDO_VERIFIED_KEY,
        SUDO_VERIFIED_SESSION_KEY,
        SUDO_PENDING_KEY,
        SUDO_ATTEMPT_KEY,
        REAUTH_KEY,
        REAUTH_USER_KEY,
        REAUTH_SESSION_KEY,
        REAUTH_TOKEN_KEY,
        POST_ENROLLMENT_SUDO_SESSION_KEY,
        GOOGLE_OAUTH_STATE_KEY,
    ] {
        session.remove(key);
    }
    let flow = campfire_app::integrations::google::sign_in::FLOW_SESSION_KEY;
    if session
        .get(flow)
        .is_some_and(|flow| flow["google_json"] == true)
    {
        session.remove(flow);
    }
}

// --- Ruby value semantics ------------------------------------------------------------------------

/// `blank?`
fn blank(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(string) => string.chars().all(char::is_whitespace),
        Value::Array(values) => values.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

/// `to_i` for the values a JSON session holds (`nil.to_i` is 0; a boolean has none, and counts
/// as 0 here where Rails would raise).
fn to_i(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().map_or(0, |float| float as i64)),
        Value::String(string) => ruby_to_i(string),
        _ => 0,
    }
}

/// `to_s`
fn to_s(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(string) => string.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use campfire_kit::session::SessionConfig;
    use campfire_kit::{CookieJar, Crypto, RailsCrypto, SharedClock};
    use std::sync::Arc;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../../../../vectors/kit_security.json")).unwrap()
    }

    fn at(time: &str) -> Timestamp {
        time.parse().unwrap()
    }

    fn crypto(vectors: &Value) -> Arc<RailsCrypto> {
        Arc::new(RailsCrypto::new(Arc::new(rails_compat::Secrets::new(
            vectors["secret_key_base"].as_str().unwrap(),
        ))))
    }

    fn jar(vectors: &Value, raw: Option<&str>) -> CookieJar {
        let clock: SharedClock =
            Arc::new(campfire_kit::clock::FrozenClock::new(at(vectors["now"]
                .as_str()
                .unwrap())));
        let header =
            raw.map(|raw| format!("_campfire_session={}", campfire_kit::cookies::escape(raw)));
        CookieJar::from_headers(header.as_deref(), crypto(vectors), clock)
    }

    /// The session Rails wrote, as the kit loads it.
    fn rails_session(vectors: &Value) -> Session {
        let jar = jar(vectors, vectors["session_keys"]["raw"].as_str());
        let mut session = Session::new(SessionConfig::default());
        session.load(&jar);
        session
    }

    /// A loaded session with no cookie yet.
    fn empty_session() -> Session {
        let jar = jar(&vectors(), None);
        let mut session = Session::new(SessionConfig::default());
        session.load(&jar);
        session
    }

    #[test]
    fn reads_the_keys_rails_wrote_as_rails_does() {
        let vectors = vectors();
        let keys = &vectors["session_keys"];
        for check in keys["checks"].as_array().unwrap() {
            let now = at(check["now"].as_str().unwrap());
            let mut session = rails_session(&vectors);
            assert_eq!(
                two_factor_pending_user_id(&session, now),
                check["two_factor_pending_user_id"].as_i64(),
                "{check}"
            );
            assert_eq!(two_factor_pending_method(&session), "password");
            assert_eq!(
                sudo_verified(&session, now),
                check["sudo_verified"].as_bool().unwrap(),
                "{check}"
            );
            assert_eq!(
                consume_google_reauthentication(&mut session, now),
                check["reauthenticated"].as_bool().unwrap(),
                "{check}"
            );
            assert!(
                !consume_google_reauthentication(&mut session, now),
                "single use"
            );
        }
        let mut session = rails_session(&vectors);
        assert_eq!(
            session.get_str(RETURN_TO_KEY),
            keys["data"][RETURN_TO_KEY].as_str()
        );
        assert_eq!(
            continue_after_sudo(&mut session, "/"),
            SudoContinuation::Replay {
                method: "patch".into(),
                path: "/account?x=1".into(),
                params: json!({ "account": { "name": "New" } })
            }
        );
        assert_eq!(
            continue_after_sudo(&mut session, "/"),
            SudoContinuation::Origin("/".into()),
            "taken"
        );
        assert_eq!(
            keys["two_factor_pending_ttl_seconds"],
            TWO_FACTOR_PENDING_TTL.as_secs()
        );
        assert_eq!(keys["sudo_timeout_seconds"], SUDO_TIMEOUT.as_secs());
        assert_eq!(keys["reauth_ttl_seconds"], REAUTH_TTL.as_secs());
    }

    /// The same state written here decrypts, with Rails' keys, to exactly what Rails wrote.
    /// (`reference-tools/kit/security_verify_rust.rb` then has Rails read this cookie too.)
    #[test]
    fn writes_the_keys_as_rails_does() {
        let vectors = vectors();
        let data = &vectors["session_keys"]["data"];
        let now = at(vectors["now"].as_str().unwrap());
        let mut jar = jar(&vectors, None);
        let mut session = Session::new(SessionConfig::default());
        session.load(&jar);
        session.insert("session_id", data["session_id"].clone());
        session.insert("_csrf_token", data["_csrf_token"].clone());
        stash_two_factor_pending(
            &mut session,
            data[TWO_FACTOR_PENDING_USER_KEY].as_i64().unwrap(),
            "password",
            now,
        );
        mark_sudo_verified(&mut session, now);
        let mut params = ParamMap::new();
        params.insert("account", Param::from_json(json!({ "name": "New" })));
        params.insert("authenticity_token", Param::Str("dropped".into()));
        store_sudo_pending_request(
            &mut session,
            SudoPendingRequest {
                method: "PATCH".into(),
                path: "/account?x=1".into(),
                params: sudo_storable_params("PATCH", &params),
                origin: sudo_origin_path(
                    Some("http://campfire.test/account/edit"),
                    "campfire.test",
                    "/",
                ),
            },
        );
        mark_reauthenticated(&mut session, now);
        session.insert(RETURN_TO_KEY, data[RETURN_TO_KEY].clone());
        session.commit(&mut jar, now).unwrap();

        let header = jar
            .set_cookie_headers(false, "campfire.test")
            .into_iter()
            .next()
            .unwrap();
        let raw = rails_compat::cookies::unescape(
            header
                .strip_prefix("_campfire_session=")
                .unwrap()
                .split(';')
                .next()
                .unwrap(),
        );
        assert_eq!(
            &crypto(&vectors)
                .decrypt_cookie("_campfire_session", &raw, now)
                .unwrap(),
            data
        );

        let output = json!({ "now": vectors["now"], "raw": raw, "data": data, "checks": vectors["session_keys"]["checks"] });
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/campfire_session_keys_rust_output.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_string_pretty(&output).unwrap()).unwrap();
    }

    #[test]
    fn a_google_step_up_holds_only_for_its_member_and_database_session() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let mut session = empty_session();
        for (user_id, session_id, holds) in [
            (7, Some(70), true),
            (8, Some(70), false),
            (7, Some(71), false),
            (7, None, false),
        ] {
            mark_reauthenticated_for(&mut session, 7, 70, now);
            let token = session
                .get(REAUTH_TOKEN_KEY)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                consume_google_reauthentication_for(&mut session, user_id, session_id, now),
                holds.then(|| GoogleReauthentication {
                    token,
                    expires_at: now + REAUTH_TTL,
                }),
                "{user_id} {session_id:?}"
            );
            for key in [
                REAUTH_KEY,
                REAUTH_USER_KEY,
                REAUTH_SESSION_KEY,
                REAUTH_TOKEN_KEY,
            ] {
                assert!(!session.contains_key(key), "spent: {key}");
            }
        }
        mark_reauthenticated(&mut session, now);
        assert!(
            consume_google_reauthentication_for(&mut session, 7, Some(70), now).is_none(),
            "an unbound step-up confirms nothing"
        );
        mark_reauthenticated_for(&mut session, 7, 70, now);
        session.remove(REAUTH_TOKEN_KEY);
        assert!(
            consume_google_reauthentication_for(&mut session, 7, Some(70), now).is_none(),
            "a step-up without its single-use token confirms nothing"
        );
        mark_reauthenticated_for(&mut session, 7, 70, now - REAUTH_TTL);
        assert!(consume_google_reauthentication_for(&mut session, 7, Some(70), now).is_none());
    }

    #[test]
    fn each_google_step_up_gets_its_own_token() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let mut first = empty_session();
        let mut second = empty_session();
        let issued = mark_reauthenticated_for(&mut first, 7, 70, now);
        mark_reauthenticated_for(&mut second, 7, 70, now);
        assert_ne!(first.get(REAUTH_TOKEN_KEY), second.get(REAUTH_TOKEN_KEY));
        assert_eq!(
            issued,
            GoogleReauthentication {
                token: first
                    .get(REAUTH_TOKEN_KEY)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned(),
                expires_at: now + REAUTH_TTL,
            },
            "the confirmation to issue is the one the session holds"
        );
    }

    #[test]
    fn deferred_post_login_sudo_belongs_to_its_session_and_is_taken_once() {
        let now = Timestamp::from_second(1_800_000_000).unwrap();
        let mut session = empty_session();
        assert!(!take_deferred_sudo(&mut session, 70, now));
        defer_sudo_until_enrollment(&mut session, 70, now);
        assert!(
            !take_deferred_sudo(&mut session, 71, now),
            "another session's"
        );
        assert!(
            !take_deferred_sudo(&mut session, 70, now),
            "spent by the mismatch"
        );
        defer_sudo_until_enrollment(&mut session, 70, now);
        assert!(take_deferred_sudo(&mut session, 70, now));
        assert!(!take_deferred_sudo(&mut session, 70, now));
        defer_sudo_until_enrollment(&mut session, 70, now);
        mark_reauthenticated_for(&mut session, 7, 70, Timestamp::from_second(1).unwrap());
        clear_confirmations(&mut session);
        for key in [
            POST_ENROLLMENT_SUDO_SESSION_KEY,
            REAUTH_KEY,
            REAUTH_USER_KEY,
            REAUTH_SESSION_KEY,
            REAUTH_TOKEN_KEY,
        ] {
            assert!(!session.contains_key(key), "{key}");
        }
    }

    #[test]
    fn deferred_post_login_sudo_expires_with_the_sudo_window() {
        let signed_in = Timestamp::from_second(1_800_000_000).unwrap();
        let mut session = empty_session();
        defer_sudo_until_enrollment(&mut session, 70, signed_in);
        assert!(
            !take_deferred_sudo(&mut session, 70, signed_in + SUDO_TIMEOUT),
            "an abandoned sign-in's marker grants no sudo once the window has passed"
        );
        assert!(!session.contains_key(POST_ENROLLMENT_SUDO_SESSION_KEY));
        defer_sudo_until_enrollment(&mut session, 70, signed_in);
        assert!(take_deferred_sudo(
            &mut session,
            70,
            signed_in + SUDO_TIMEOUT - SignedDuration::from_secs(1)
        ));
        session.insert(POST_ENROLLMENT_SUDO_SESSION_KEY, 70);
        assert!(
            !take_deferred_sudo(&mut session, 70, signed_in),
            "a marker without its time grants nothing"
        );
    }

    #[test]
    fn a_new_session_drops_the_previous_members_confirmations() {
        let vectors = vectors();
        let mut session = rails_session(&vectors);
        clear_confirmations(&mut session);
        for key in [SUDO_VERIFIED_KEY, SUDO_PENDING_KEY, REAUTH_KEY] {
            assert!(!session.contains_key(key), "{key}");
        }
        assert!(session.contains_key(TWO_FACTOR_PENDING_USER_KEY));
        assert!(session.contains_key(RETURN_TO_KEY));
    }

    #[test]
    fn a_new_session_drops_the_spas_google_confirmation_in_flight_but_not_the_retained_one() {
        let vectors = vectors();
        let flow = campfire_app::integrations::google::sign_in::FLOW_SESSION_KEY;
        let mut session = rails_session(&vectors);
        session.insert(flow, json!({ "purpose": "sudo", "google_json": true, "attempt": "attempt-0000000000000001" }));
        session.insert(
            SUDO_ATTEMPT_KEY,
            json!({ "id": "attempt-0000000000000001" }),
        );
        clear_confirmations(&mut session);
        assert!(!session.contains_key(flow));
        assert!(!session.contains_key(SUDO_ATTEMPT_KEY));

        // The retained page's flow (and sign-in's own) is left as Rails leaves it.
        session.insert(flow, json!({ "purpose": "sudo" }));
        clear_confirmations(&mut session);
        assert!(session.contains_key(flow));
    }

    #[test]
    fn only_scalar_params_without_secrets_are_stored() {
        let params = |value: Value| match Param::from_json(value) {
            Param::Hash(map) => map,
            _ => unreachable!(),
        };
        let plain = params(
            json!({ "account": { "name": "N", "tags": ["a", 1, null, true] }, "controller": "x", "action": "y" }),
        );
        assert_eq!(
            sudo_storable_params("PATCH", &plain),
            Some(json!({ "account": { "name": "N", "tags": ["a", 1, true] } }))
        );
        assert_eq!(sudo_storable_params("GET", &plain), None);
        assert_eq!(
            sudo_storable_params("POST", &params(json!({ "user": { "password": "x" } }))),
            None
        );
        assert_eq!(
            sudo_storable_params("POST", &params(json!({ "bot_key": "x" }))),
            None
        );
        assert_eq!(
            sudo_storable_params(
                "POST",
                &params(json!({ "a": { "b": { "c": { "d": { "e": 1 } } } } }))
            ),
            None,
            "five deep"
        );
        assert!(
            sudo_storable_params(
                "POST",
                &params(json!({ "a": { "b": { "c": { "d": 1 } } } }))
            )
            .is_some()
        );
        // 2048 bytes as ActiveSupport encodes it: each `<` is six.
        let fits = "x".repeat(2048 - r#"{"a":""}"#.len());
        assert!(sudo_storable_params("POST", &params(json!({ "a": fits }))).is_some());
        let escaped = format!("<{}", "x".repeat(2048 - r#"{"a":""}"#.len() - 6));
        assert!(sudo_storable_params("POST", &params(json!({ "a": escaped }))).is_some());
        let over = format!("<{}", "x".repeat(2048 - r#"{"a":""}"#.len() - 5));
        assert_eq!(
            sudo_storable_params("POST", &params(json!({ "a": over }))),
            None
        );
    }

    #[test]
    fn continues_like_the_reference() {
        let vectors = vectors();
        let mut session = rails_session(&vectors);
        let mut stash = |value: Value| {
            session.insert(SUDO_PENDING_KEY, value);
            continue_after_sudo(&mut session, "/")
        };
        assert_eq!(
            stash(json!({ "method": "get", "path": "/account/edit", "params": null })),
            SudoContinuation::Redirect("/account/edit".into())
        );
        assert_eq!(
            stash(json!({ "method": "GET", "path": "//evil.test/x", "origin": "/o" })),
            SudoContinuation::Origin("/o".into())
        );
        assert_eq!(
            stash(json!({ "method": "POST", "path": "/x", "params": null, "origin": "" })),
            SudoContinuation::Origin("/".into())
        );
        assert_eq!(
            stash(json!("not a hash")),
            SudoContinuation::Origin("/".into())
        );
        assert_eq!(
            stash(json!({ "method": "DELETE", "path": "/x", "params": {} })),
            SudoContinuation::Replay {
                method: "delete".into(),
                path: "/x".into(),
                params: json!({})
            }
        );
    }

    #[test]
    fn origin_is_the_same_host_referrer_path() {
        assert_eq!(sudo_origin_path(None, "campfire.test", "/"), "/");
        assert_eq!(sudo_origin_path(Some(" "), "campfire.test", "/"), "/");
        assert_eq!(
            sudo_origin_path(
                Some("http://campfire.test/rooms/1?x=1"),
                "campfire.test",
                "/"
            ),
            "/rooms/1"
        );
        assert_eq!(
            sudo_origin_path(Some("https://campfire.test"), "campfire.test", "/"),
            "/"
        );
        assert_eq!(
            sudo_origin_path(Some("https://evil.test/rooms/1"), "campfire.test", "/"),
            "/"
        );
        assert_eq!(
            sudo_origin_path(Some("/rooms/1"), "campfire.test", "/"),
            "/"
        );
        assert_eq!(
            sudo_origin_path(Some("http://campfire.test/a b"), "campfire.test", "/"),
            "/",
            "InvalidURIError"
        );
    }

    #[test]
    fn pending_second_factor_values_are_read_like_ruby() {
        let vectors = vectors();
        let now = at(vectors["now"].as_str().unwrap());
        let mut session = rails_session(&vectors);
        session.insert(TWO_FACTOR_PENDING_USER_KEY, "7abc");
        session.insert(TWO_FACTOR_PENDING_EXPIRY_KEY, now.as_second().to_string());
        assert_eq!(
            two_factor_pending_user_id(&session, now),
            Some(7),
            "expiring this second still counts"
        );
        session.insert(TWO_FACTOR_PENDING_EXPIRY_KEY, " ");
        assert_eq!(two_factor_pending_user_id(&session, now), None);
        session.insert(TWO_FACTOR_PENDING_METHOD_KEY, " ");
        assert_eq!(two_factor_pending_method(&session), "unknown");
        clear_two_factor_pending(&mut session);
        assert_eq!(two_factor_pending_user_id(&session, now), None);
        assert!(!session.contains_key(TWO_FACTOR_PENDING_METHOD_KEY));
    }
}
