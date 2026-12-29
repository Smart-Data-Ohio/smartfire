//! `/api/v1/settings` (S7): the signed-in person's settings, the SPA's twin of the classic
//! profile page. Every write runs the classic controller's save path (`users/profiles#update`,
//! `users/notification_settings#update`, `users/statuses#update`, `users/dnd_allowances`,
//! `users/sessions`, `users/push_subscriptions`, and personal integration connections), so the
//! rows, audit entries, jobs and broadcasts are the classic ones. Only the request (typed JSON
//! instead of a form) and the answer (the settings or integrations instead of a redirect) differ.

use axum::Router;
use axum::routing::{get, patch, post, put};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_controllers::controllers::{fizzy_connections, github, google_connections};
use campfire_db::models::audit_log::{Actor, Context};
use campfire_db::models::user::profile_settings::{self, INBOX_KEYS};
use campfire_db::models::user_status_settings::clock_time_to_minutes;
use campfire_db::{
    DndAllowedUser, Errors, Membership, PushSubscription, Session, User, UserChanges,
    UserStatusSettings,
};
use campfire_kit::{Ctx, Error, Kit, Param, Result, StatusCode, action, unparsed_action};
use campfire_people::controllers::{
    qr_code, two_factor,
    users::push_subscriptions::{self, test_notifications},
};
use campfire_runtime::authentication::{self, CurrentBrowser};
use campfire_runtime::concerns::{self, Authentication, Before, current_session};
use campfire_runtime::context::db_error;
use campfire_runtime::presenters::attachments::{self, Assignment, Record};
use campfire_runtime::presenters::{self, profile_sections};
use campfire_runtime::transfer_links;
use serde::de::DeserializeOwned;

use crate::dto::time;
use crate::error::{fail, not_found, prepare, respond, validation};

/// The largest settings body read: a profile with a long bio, or twenty keyword alerts.
const BODY_LIMIT: usize = 64 * 1024;

/// The settings routes, merged into [`crate::routes`].
pub fn routes() -> Router<Kit> {
    Router::new()
        .route("/api/v1/settings", get(action(show)))
        .route(
            "/api/v1/settings/profile",
            patch(unparsed_action(update_profile)),
        )
        .route(
            "/api/v1/settings/avatar",
            put(unparsed_action(update_avatar)).delete(unparsed_action(remove_avatar)),
        )
        .route(
            "/api/v1/settings/banner",
            put(unparsed_action(update_banner)).delete(unparsed_action(remove_banner)),
        )
        .route(
            "/api/v1/settings/appearance",
            patch(unparsed_action(update_appearance)),
        )
        .route(
            "/api/v1/settings/calls",
            patch(unparsed_action(update_calls)),
        )
        .route(
            "/api/v1/settings/notifications",
            patch(unparsed_action(update_notifications)),
        )
        .route(
            "/api/v1/settings/status",
            patch(unparsed_action(update_status)),
        )
        .route(
            "/api/v1/settings/summary",
            patch(unparsed_action(update_summary)),
        )
        .route(
            "/api/v1/settings/dnd_allowances/{user_id}",
            post(action(allow_through_dnd)).delete(action(disallow_through_dnd)),
        )
        .route("/api/v1/settings/sessions", get(action(sessions)))
        .route(
            "/api/v1/settings/sessions/revoke_others",
            post(action(revoke_other_sessions)),
        )
        .route(
            "/api/v1/settings/sessions/{id}",
            axum::routing::delete(action(revoke_session)),
        )
        .route(
            "/api/v1/settings/push_subscriptions",
            get(action(push_subscriptions)).post(unparsed_action(create_push_subscription)),
        )
        .route(
            "/api/v1/settings/push_subscriptions/key",
            get(action(push_public_key)),
        )
        .route(
            "/api/v1/settings/push_subscriptions/{id}",
            axum::routing::delete(action(remove_push_subscription)),
        )
        .route(
            "/api/v1/settings/github_connection",
            put(unparsed_action(connect_github)).delete(action(disconnect_github)),
        )
        .route(
            "/api/v1/settings/fizzy_connection",
            put(unparsed_action(connect_fizzy)).delete(action(disconnect_fizzy)),
        )
        .route(
            "/api/v1/google/connect",
            post(unparsed_action(connect_google)),
        )
        .route(
            "/api/v1/settings/google_connection",
            axum::routing::delete(action(disconnect_google)),
        )
        .route("/api/v1/settings/account", get(action(account)))
        .route(
            "/api/v1/settings/two_factor/backup_codes",
            post(unparsed_action(backup_codes)),
        )
        .route(
            "/api/v1/settings/two_factor",
            axum::routing::delete(unparsed_action(disable_two_factor)),
        )
        .route(
            "/api/v1/settings/two_factor/devices/{id}",
            axum::routing::delete(unparsed_action(forget_device)),
        )
        .route(
            "/api/v1/settings/two_factor/devices",
            axum::routing::delete(unparsed_action(forget_all_devices)),
        )
        .route(
            "/api/v1/settings/push_subscriptions/{id}/test",
            post(action(test_push)),
        )
}

macro_rules! endpoint {
    ($(#[$doc:meta])* $name:ident => $body:ident) => {
        $(#[$doc])*
        pub async fn $name(c: &mut Ctx) -> Result {
            prepare(c);
            let result = $body(c).await;
            respond(c, result)
        }
    };
}

endpoint!(
    /// `GET /api/v1/settings`
    show => show_settings
);
endpoint!(
    /// `PATCH /api/v1/settings/profile`
    update_profile => save_profile
);
endpoint!(
    /// `PUT /api/v1/settings/avatar`
    update_avatar => attach_avatar
);
endpoint!(
    /// `DELETE /api/v1/settings/avatar`
    remove_avatar => detach_avatar
);
endpoint!(
    /// `PUT /api/v1/settings/banner`
    update_banner => attach_banner
);
endpoint!(
    /// `DELETE /api/v1/settings/banner`
    remove_banner => detach_banner
);
endpoint!(
    /// `PATCH /api/v1/settings/appearance`
    update_appearance => save_appearance
);
endpoint!(
    /// `PATCH /api/v1/settings/calls`
    update_calls => save_calls
);
endpoint!(
    /// `PATCH /api/v1/settings/notifications`
    update_notifications => save_notifications
);
endpoint!(
    /// `PATCH /api/v1/settings/status`
    update_status => save_status
);
endpoint!(
    /// `PATCH /api/v1/settings/summary`
    update_summary => save_summary
);
endpoint!(
    /// `POST /api/v1/settings/dnd_allowances/:user_id`
    allow_through_dnd => create_dnd_allowance
);
endpoint!(
    /// `DELETE /api/v1/settings/dnd_allowances/:user_id`
    disallow_through_dnd => destroy_dnd_allowance
);
endpoint!(
    /// `GET /api/v1/settings/sessions`
    sessions => index_sessions
);
endpoint!(
    /// `DELETE /api/v1/settings/sessions/:id`
    revoke_session => destroy_session
);
endpoint!(
    /// `POST /api/v1/settings/sessions/revoke_others`
    revoke_other_sessions => destroy_other_sessions
);
endpoint!(
    /// `GET /api/v1/settings/push_subscriptions`
    push_subscriptions => index_push_subscriptions
);
endpoint!(
    /// `GET /api/v1/settings/push_subscriptions/key`
    push_public_key => show_push_public_key
);
endpoint!(
    /// `POST /api/v1/settings/push_subscriptions`
    create_push_subscription => enroll_push_subscription
);
endpoint!(
    /// `DELETE /api/v1/settings/push_subscriptions/:id`
    remove_push_subscription => destroy_push_subscription
);

endpoint!(
    /// `PUT /api/v1/settings/github_connection`
    connect_github => link_github
);
endpoint!(
    /// `DELETE /api/v1/settings/github_connection`
    disconnect_github => unlink_github
);
endpoint!(
    /// `PUT /api/v1/settings/fizzy_connection`
    connect_fizzy => link_fizzy
);
endpoint!(
    /// `DELETE /api/v1/settings/fizzy_connection`
    disconnect_fizzy => unlink_fizzy
);
endpoint!(
    /// `POST /api/v1/google/connect`
    connect_google => start_google_connection
);
endpoint!(
    /// `DELETE /api/v1/settings/google_connection`
    disconnect_google => unlink_google
);
endpoint!(
    /// `GET /api/v1/settings/account`
    account => show_account
);
endpoint!(
    /// `POST /api/v1/settings/two_factor/backup_codes`
    backup_codes => regenerate_backup_codes
);
endpoint!(
    /// `DELETE /api/v1/settings/two_factor`
    disable_two_factor => destroy_two_factor
);
endpoint!(
    /// `DELETE /api/v1/settings/two_factor/devices/:id`
    forget_device => destroy_device
);
endpoint!(
    /// `DELETE /api/v1/settings/two_factor/devices`
    forget_all_devices => destroy_all_devices
);
endpoint!(
    /// `POST /api/v1/settings/push_subscriptions/:id/test`
    test_push => create_test_push
);

async fn before_actions(c: &mut Ctx) -> Result<()> {
    concerns::before_actions(
        c,
        Before {
            authentication: Authentication::JsonUnauthorized,
            ..Before::default()
        },
    )
    .await
}

/// The signed-in person, as the before-actions loaded them.
async fn viewer(c: &mut Ctx) -> Result<User> {
    before_actions(c).await?;
    Ok(concerns::require_current_user(c)?.clone())
}

/// The JSON body as `T`; anything else is a 422.
async fn body<T: DeserializeOwned>(c: &mut Ctx) -> Result<T> {
    let bytes = c.read_body(BODY_LIMIT).await;
    serde_json::from_slice(&bytes).map_err(|error| {
        fail(
            c,
            api::ApiError::Validation {
                message: format!("The request body isn't valid: {error}"),
                fields: Default::default(),
            },
        )
    })
}

/// A rejected change, in the envelope the database's validation errors take.
fn invalid(errors: Errors) -> Error {
    Error::internal(campfire_db::Error::RecordInvalid(errors))
}

/// `two_factor#audit_context`: who did it, from where.
fn audit_context(c: &Ctx) -> Result<Context> {
    Ok(Context {
        actor: concerns::current_user(c).map(Actor::from),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_string),
    })
}

/// Every settings write publishes the same snapshot it returns to the writer.
async fn reply(c: &mut Ctx, id: i64) -> Result {
    let settings = load(c, id).await?;
    campfire_app::cable::sync::settings_updated(&c.app().cable, settings.clone());
    c.json(StatusCode::OK, &settings)
}

async fn show_settings(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let settings = load(c, user.id).await?;
    c.json(StatusCode::OK, &settings)
}

/// Every section of the classic profile page, from the presenters that page renders from.
pub(crate) async fn load(c: &mut Ctx, id: i64) -> Result<api::Settings> {
    let now = c.now();
    let secrets = c.app().secrets.clone();
    let storage = c.app().storage.clone();
    let (user, status, sections, appearance, avatar_attached, banner, message_sound, summary_pref) =
        c.app()
            .db
            .read_snapshot(move |conn| {
                let user = User::find(conn, id)?;
                let status = UserStatusSettings::find(conn, id)?;
                let sections = profile_sections::load(conn, id, now)?;
                let appearance = profile_settings::appearance(conn, id)?;
                let attached = attachments::attached_blob(conn, "User", id, "avatar")?.is_some();
                let banner = crate::dto::profile_banners(conn, &[id])?.remove(&id);
                let message_sound = crate::notification_sounds::selected_sound(
                    conn,
                    &storage,
                    id,
                    status.notification_preferences.message_sound_id,
                )?;
                let summary_pref = campfire_db::UserSummaryPreference::find(conn, id)?;
                Ok((
                    user,
                    status,
                    sections,
                    appearance,
                    attached,
                    banner,
                    message_sound,
                    summary_pref,
                ))
            })
            .await
            .map_err(db_error)?;
    let integrations = integrations(c, id).await?;
    let now = campfire_db::Timestamp::from_jiff(now);
    let (banner_url, banner_still_url) = crate::dto::banner_paths(&secrets, id, banner);
    Ok(api::Settings {
        revision: status.notification_preferences.settings_revision,
        evaluated_at: now.to_evaluation_time(),
        profile: api::ProfileSettings {
            user_id: user.id,
            name: user.name.clone(),
            email_address: user.email_address.clone(),
            bio: user.bio.clone(),
            avatar_url: presenters::avatar_path(&secrets, &user),
            avatar_attached,
            has_password: user
                .password_digest
                .as_deref()
                .is_some_and(|digest| !campfire_richtext::ruby::is_blank(digest)),
            github_login: sections.github_login.clone(),
            github_verified: sections.github_verified,
            bot: user.is_bot(),
            pronouns: user.pronouns.clone(),
            nickname: user.nickname.clone(),
            banner_url,
            banner_still_url,
        },
        appearance: api::AppearanceSettings {
            theme: theme(&appearance.theme),
            text_size: api::TextSize::from_stored(&appearance.text_size),
            time_zone: appearance
                .time_zone
                .as_deref()
                .and_then(profile_settings::zone_identifier),
            time_zones: campfire_presentation::users::profile_time_zones()
                .iter()
                .map(|(label, value)| api::TimeZoneChoice {
                    label: label.clone(),
                    value: value.clone(),
                })
                .collect(),
            appearance_preferences: appearance
                .appearance_preferences
                .map(api::AppearancePreferences),
        },
        notifications: api::NotificationSettings {
            default_notification_level: notification_level(
                status.notification_preferences.default_notification_level,
            ),
            room_notification_levels: status
                .notification_preferences
                .room_notification_levels
                .iter()
                .map(|(id, level)| (id.to_string(), level.map(notification_level)))
                .collect(),
            room_mute_until: active_mutes(
                &status.notification_preferences.room_mute_until,
                now.jiff(),
            ),
            room_category_mute_until: active_mutes(
                &status.notification_preferences.room_category_mute_until,
                now.jiff(),
            ),
            workspace_category_mute_until: active_mutes(
                &status
                    .notification_preferences
                    .workspace_category_mute_until,
                now.jiff(),
            ),
            dnd_enabled: sections.notifications.manual_dnd,
            quiet_hours_enabled: sections.notifications.quiet_hours,
            quiet_hours_start: sections.notifications.quiet_start.clone(),
            quiet_hours_end: sections.notifications.quiet_end.clone(),
            meeting_dnd_enabled: sections.notifications.meeting_dnd,
            ooo_notify_enabled: sections.notifications.ooo_notify,
            allowed_people: sections
                .notifications
                .allowed_people
                .iter()
                .map(|(user_id, name)| api::DndAllowedPerson {
                    user_id: *user_id,
                    name: name.clone(),
                })
                .collect(),
            keyword_alerts: sections
                .notifications
                .keywords
                .lines()
                .map(str::to_string)
                .collect(),
            inbox: sections
                .inbox
                .iter()
                .map(|switch| api::InboxSwitch {
                    key: switch.key.clone(),
                    label: switch.label.to_string(),
                    description: switch.description.to_string(),
                    enabled: switch.enabled,
                })
                .collect(),
            message_sound: status.notification_preferences.plays_message_sound(),
            message_sound_url: message_sound.as_ref().map(|(url, _)| url.clone()),
            message_sound_volume: message_sound.map_or(100, |(_, volume)| volume),
            message_chime_volume: status.notification_preferences.chime_volume(),
        },
        status: api::StatusSettings {
            presence_setting: match status.presence_setting.as_str() {
                "dnd" => api::PresenceSetting::Dnd,
                "invisible" => api::PresenceSetting::Invisible,
                _ => api::PresenceSetting::Auto,
            },
            custom_status_emoji: status.custom_status_emoji.clone(),
            custom_status_text: status.custom_status_text.clone(),
            custom_status_expires_at: status.custom_status_expires_at.map(time),
            meeting_status_enabled: status.meeting_status_enabled,
            ooo_calendar_enabled: status.ooo_calendar_enabled,
            ooo_until: status.ooo_until_effective(now).map(time),
            ooo_manual: status.manual_ooo_active(now),
            ooo_note: status.ooo_note.clone(),
            calendar_error: sections.status.fetch_error.clone(),
        },
        calls: api::CallSettings {
            voice_mode: match sections.voice_mode.as_str() {
                "push_to_talk" => api::VoiceMode::PushToTalk,
                _ => api::VoiceMode::VoiceActivity,
            },
            push_to_talk_key: sections.push_to_talk_key.clone(),
        },
        integrations,
        summary: Some(api::SummarySettings {
            summary_agent_id: summary_pref.summary_agent_id,
            summary_prompt: summary_pref.summary_prompt,
            max_prompt_chars: campfire_db::models::summary::MAX_PROMPT_CHARS as u32,
        }),
    })
}

/// The integration state shown by both settings reads and connection replies. Classic profile
/// presenters repair unreadable tokens; a JSON reply must not add those unrelated writes to an
/// action, so inspect the same tokens without changing their rows.
async fn integrations(c: &Ctx, id: i64) -> Result<api::IntegrationSettings> {
    use campfire_app::integrations::{fizzy::accounts as fizzy, github::accounts as github};
    let now = c.now();
    let (google, github, fizzy) = c
        .app()
        .db
        .read(move |conn| {
            Ok((
                profile_sections::load(conn, id, now)?.google,
                github::Account::for_user(conn, id)?,
                fizzy::Account::for_user(conn, id)?,
            ))
        })
        .await
        .map_err(db_error)?;
    let crypto = rails_compat::ar_encryption::ArEncryption::new(&c.app().secrets);
    let github = match github {
        None => api::Connection::Missing,
        Some(account) if !account.connected() => api::Connection::Rejected {
            reason: account.disconnected_reason,
        },
        Some(account) => {
            let token = account.decrypt_access_token(&crypto);
            usable_connection(
                api::Connection::Connected {
                    app_token: account.app_token(),
                    name: account.github_login,
                    workspace: None,
                },
                token,
                account.disconnected_reason,
                github::UNREADABLE_TOKEN_REASON,
            )
        }
    };
    let fizzy = match fizzy {
        None => api::Connection::Missing,
        Some(account) if !account.connected() => api::Connection::Rejected {
            reason: account
                .disconnected_reason
                .filter(|s| !campfire_richtext::ruby::is_blank(s)),
        },
        Some(account) => {
            let token = account.decrypt_access_token(&crypto);
            usable_connection(
                api::Connection::Connected {
                    name: account.fizzy_user_name.unwrap_or_default(),
                    workspace: account.account_name,
                    app_token: false,
                },
                token,
                account
                    .disconnected_reason
                    .filter(|s| !campfire_richtext::ruby::is_blank(s)),
                fizzy::UNREADABLE_TOKEN_REASON,
            )
        }
    };
    Ok(api::IntegrationSettings {
        google: api::GoogleIntegration {
            sign_in_configured: c.app().google.sign_in().config.configured(),
            identity_email: google.identity_email,
            calendar_configured: c.app().google.api().config.configured(),
            connected: google.connected,
            calendar: google.calendar,
            drive: google.drive,
            email: google.account_exists.then_some(google.email),
        },
        github,
        github_app_configured: c.app().github_app.configured(),
        fizzy,
        manage_path: "/users/me/profile".into(),
        slack_import_path: "/slack/imports".into(),
    })
}

fn usable_connection(
    connected: api::Connection,
    token: std::result::Result<Option<String>, rails_compat::ar_encryption::DecryptionError>,
    reason: Option<String>,
    unreadable: &str,
) -> api::Connection {
    match token {
        Ok(Some(_)) => connected,
        Ok(None) => api::Connection::Rejected { reason },
        Err(_) => api::Connection::Rejected {
            reason: Some(unreadable.into()),
        },
    }
}

fn theme(value: &str) -> api::Theme {
    match value {
        "light" => api::Theme::Light,
        "dark" => api::Theme::Dark,
        _ => api::Theme::System,
    }
}

fn theme_value(theme: api::Theme) -> String {
    match theme {
        api::Theme::Light => "light",
        api::Theme::Dark => "dark",
        api::Theme::System => "system",
    }
    .into()
}

fn voice_mode_value(mode: api::VoiceMode) -> String {
    match mode {
        api::VoiceMode::VoiceActivity => "voice_activity",
        api::VoiceMode::PushToTalk => "push_to_talk",
    }
    .into()
}

/// The write `users/profiles#update` makes: the user's columns (with the email and password
/// audits) and the profile settings, in one transaction.
async fn write_profile(
    c: &mut Ctx,
    user: User,
    changes: UserChanges,
    settings: profile_settings::Changes,
    audit_email_change: bool,
) -> Result<()> {
    let audit = audit_context(c)?;
    let session_id = current_session(c).map(|session| session.id);
    let push_endpoint = concerns::current_push_endpoint(c);
    let saved = c
        .app()
        .db
        .write(move |tx| {
            let mut user = user;
            if !authentication::update_profile(
                tx,
                &mut user,
                changes,
                audit_email_change,
                CurrentBrowser {
                    session_id,
                    push_endpoint: push_endpoint.as_deref(),
                },
                false,
                &audit,
            )? {
                return Ok(false);
            }
            profile_settings::update(tx, user.id, settings)?;
            profile_settings::bump_revision(tx, user.id)?;
            Ok(true)
        })
        .await
        .map_err(Error::internal)?;
    if !saved {
        return campfire_kit::halt(c.head(StatusCode::UNAUTHORIZED));
    }
    Ok(())
}

async fn save_profile(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateProfile = body(c).await?;
    let id = user.id;
    let identity_changing = update.name.is_some()
        || update.nickname.is_some()
        || update.pronouns.is_some()
        || update.bio.is_some();
    // A linked GitHub account owns the username.
    let github_verified = c
        .app()
        .db
        .read(move |conn| {
            Ok(
                campfire_app::integrations::github::accounts::Account::for_user(conn, id)?
                    .is_some_and(|account| account.connected()),
            )
        })
        .await
        .map_err(db_error)?;
    let email_change_requested = update
        .email_address
        .as_deref()
        .is_some_and(|email| user.email_change_requested(email));
    // `password=` ignores an empty password.
    let new_password = update.password.filter(|password| !password.is_empty());
    let current_password = update
        .current_password
        .filter(|password| !campfire_richtext::ruby::is_blank(password));
    if email_change_requested || new_password.is_some() {
        let confirmed = confirm_current_password(c, &user, current_password).await?;
        if email_change_requested && !confirmed && has_password(&user) {
            let message = "is required to change your email address";
            return Err(fail(c, validation("currentPassword", message)));
        }
        if !confirmed {
            confirm_without_password(c).await?;
        }
    }
    let changes = UserChanges {
        name: update.name,
        email_address: update.email_address.map(Some),
        password_digest: concerns::password_digest(c, new_password).await?,
        bio: update.bio.map(Some),
        pronouns: update.pronouns.map(Some),
        nickname: update.nickname.map(Some),
        ..UserChanges::default()
    };
    let settings = profile_settings::Changes {
        github_login: if github_verified {
            None
        } else {
            update.github_login
        },
        ..profile_settings::Changes::default()
    };
    write_profile(c, user, changes, settings, email_change_requested).await?;
    if identity_changing {
        publish_identity(c, id).await?;
    }
    reply(c, id).await
}

fn has_password(user: &User) -> bool {
    user.password_digest
        .as_deref()
        .is_some_and(|digest| !campfire_richtext::ruby::is_blank(digest))
}

/// Whether `submitted` is the member's current password; false when they sent none or have none.
/// A wrong one is refused, and guesses count toward the account's confirmation limit.
async fn confirm_current_password(
    c: &mut Ctx,
    user: &User,
    submitted: Option<String>,
) -> Result<bool> {
    let Some(password) = submitted.filter(|_| has_password(user)) else {
        return Ok(false);
    };
    if concerns::sudo::too_many_attempts(c)? {
        return Err(fail(
            c,
            api::ApiError::RateLimited {
                message: concerns::sudo::TOO_MANY_ATTEMPTS.into(),
                retry_after: 0,
            },
        ));
    }
    let existing = user.clone();
    let confirmed = tokio::task::spawn_blocking(move || existing.authenticate(&password))
        .await
        .map_err(Error::internal)?;
    if !confirmed {
        return Err(fail(c, validation("currentPassword", "is incorrect")));
    }
    Ok(true)
}

/// A new password without the current one needs a fresh sudo confirmation, which is also how a
/// member who signs in with Google sets their first password or changes their email address (where
/// a reset link goes).
async fn confirm_without_password(c: &mut Ctx) -> Result<()> {
    concerns::sudo::require_sudo_mode_if_possible(c).await
}

/// `user.updated` for everyone, with the person as the directory has them, and their direct
/// conversations' sidebar rows: how a new name, avatar or banner reaches other clients.
pub(crate) async fn publish_identity(c: &mut Ctx, id: i64) -> Result<()> {
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let secrets = c.app().secrets.clone();
    let (user, rooms) = c
        .app()
        .db
        .read(move |conn| {
            let user = crate::dto::users(conn, &secrets, [id], now)?.remove(0);
            let rooms = campfire_db::Room::for_user(conn, id)?
                .into_iter()
                .filter(campfire_db::Room::direct)
                .collect::<Vec<_>>();
            Ok((user, rooms))
        })
        .await
        .map_err(db_error)?;
    c.app().broadcasts.user_updated(user, &rooms);
    Ok(())
}

async fn attach_avatar(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateAvatar = body(c).await?;
    let verified = campfire_storage::paths::verify_signed_blob_id(
        &*c.app().storage.verifier,
        &update.signed_id,
        c.app().clock.now(),
    );
    if verified.is_none() {
        return Err(fail(c, validation("signedId", "isn't an uploaded file")));
    }
    assign_avatar(c, user.id, Assignment::Signed(update.signed_id)).await
}

async fn save_summary(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateSummarySettings = body(c).await?;
    let id = user.id;
    let saved = c
        .app()
        .db
        .write(move |tx| {
            campfire_db::UserSummaryPreference::save(
                tx,
                id,
                update.summary_agent_id,
                &update.summary_prompt,
            )
        })
        .await
        .map_err(Error::internal)?;
    if let Err((field, message)) = saved {
        return Err(fail(c, validation(field, message)));
    }
    reply(c, id).await
}

async fn detach_avatar(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    assign_avatar(c, user.id, Assignment::Delete).await
}

async fn assign_avatar(c: &mut Ctx, id: i64, avatar: Assignment) -> Result {
    let avatar = avatar.stage(c.app()).await?;
    c.app()
        .db
        .write(move |tx| {
            if let Assignment::Existing(blob) = &avatar {
                claim_own_image(tx, blob.id, id, "avatar")?;
            }
            attachments::assign(tx, Record::user(id), "avatar", avatar)?;
            profile_settings::bump_revision(tx, id)
        })
        .await
        .map_err(Error::internal)?;
    publish_identity(c, id).await?;
    reply(c, id).await
}

/// The profile banner goes through the workspace banner's checks and still, within the
/// workspace's upload limit. Only a fresh upload of the person's own can become it.
async fn attach_banner(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let id = user.id;
    let update: api::UpdateProfileBanner = body(c).await?;
    let limit = campfire_runtime::active_storage::upload_limit_bytes(c.app()).await?;
    let limit = (limit.max(0) as u64).min(campfire_storage::branding::MAX_BYTES);
    let prepared = crate::branding_images::prepare(
        c,
        &update.signed_id,
        campfire_storage::branding::Kind::Banner,
        limit,
    )
    .await?;
    let blob = prepared.blob.clone();
    let storage = c.app().storage.clone();
    let secrets = c.app().secrets.clone();
    c.app()
        .db
        .write(move |tx| {
            claim_own_image(tx, blob.id, id, "banner")?;
            crate::branding_images::save(
                tx,
                &storage,
                rails_compat::blob_branding::Marker::new(&secrets),
                prepared,
            )?;
            attachments::assign(
                tx,
                Record::user_banner(id, &secrets),
                "banner",
                Assignment::Existing(blob),
            )?;
            profile_settings::bump_revision(tx, id)
        })
        .await
        .map_err(Error::internal)?;
    publish_identity(c, id).await?;
    reply(c, id).await
}

/// Refuses, as `signedId`, a blob that isn't `user_id`'s own direct upload or that is attached
/// anywhere but their `name` slot (a message, their other image). It runs in the writer
/// transaction that attaches the blob, so nothing can claim it in between.
fn claim_own_image(
    tx: &mut campfire_db::Tx<'_>,
    blob_id: i64,
    user_id: i64,
    name: &'static str,
) -> campfire_db::Result<()> {
    let blob = campfire_storage::Blob::find(tx.conn(), blob_id)
        .map_err(attachments::storage_error)?
        .ok_or(campfire_db::Error::RecordNotFound("ActiveStorage::Blob"))?;
    let uploader = blob
        .metadata
        .get("uploader_id")
        .and_then(campfire_storage::Json::as_i64);
    let attached: bool = tx.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM active_storage_attachments WHERE blob_id = ?1 \
         AND NOT (record_type = 'User' AND record_id = ?2 AND name = ?3))",
        rusqlite::params![blob_id, user_id, name],
        |row| row.get(0),
    )?;
    let mut errors = Errors::default();
    if uploader != Some(user_id) || attached {
        errors.add("signed_id", "must be an image you uploaded");
    }
    errors.into_result()
}

async fn detach_banner(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let id = user.id;
    let secrets = c.app().secrets.clone();
    let removed = c
        .app()
        .db
        .write(move |tx| {
            let removed = attachments::destroy(tx, Record::user_banner(id, &secrets), "banner")?;
            profile_settings::bump_revision(tx, id)?;
            Ok(removed)
        })
        .await
        .map_err(Error::internal)?;
    if removed {
        publish_identity(c, id).await?;
    }
    reply(c, id).await
}

async fn save_appearance(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateAppearance = body(c).await?;
    let id = user.id;
    let changes = UserChanges {
        time_zone_explicit: update.time_zone.is_some().then_some(true),
        time_zone: update.time_zone.clone().map(Some),
        ..UserChanges::default()
    };
    let settings = profile_settings::Changes {
        theme: update.theme.map(theme_value),
        text_size: update.text_size.map(|size| size.as_str().into()),
        time_zone: update.time_zone,
        appearance_preferences: update
            .appearance_preferences
            .map(|preferences| preferences.0),
        ..profile_settings::Changes::default()
    };
    write_profile(c, user, changes, settings, false).await?;
    reply(c, id).await
}

async fn save_calls(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateCalls = body(c).await?;
    let id = user.id;
    let settings = profile_settings::Changes {
        voice_mode: update.voice_mode.map(voice_mode_value),
        push_to_talk_key: update.push_to_talk_key,
        ..profile_settings::Changes::default()
    };
    write_profile(c, user, UserChanges::default(), settings, false).await?;
    reply(c, id).await
}

fn notification_level(
    level: campfire_db::models::notification_policy::NotificationLevel,
) -> api::NotificationLevel {
    use campfire_db::models::notification_policy::NotificationLevel as Level;
    match level {
        Level::Everything => api::NotificationLevel::Everything,
        Level::Mentions => api::NotificationLevel::Mentions,
        Level::Nothing => api::NotificationLevel::Nothing,
    }
}
fn stored_notification_level(
    level: api::NotificationLevel,
) -> campfire_db::models::notification_policy::NotificationLevel {
    use campfire_db::models::notification_policy::NotificationLevel as Level;
    match level {
        api::NotificationLevel::Everything => Level::Everything,
        api::NotificationLevel::Mentions => Level::Mentions,
        api::NotificationLevel::Nothing => Level::Nothing,
    }
}

async fn save_notifications(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateNotifications = body(c).await?;
    if update
        .message_chime_volume
        .is_some_and(|volume| !(0..=100).contains(&volume))
    {
        return Err(fail(
            c,
            validation("messageChimeVolume", "must be between 0 and 100"),
        ));
    }
    let id = user.id;
    let mut settings = c
        .app()
        .db
        .read(move |conn| UserStatusSettings::find(conn, id))
        .await
        .map_err(db_error)?;
    for (value, field) in [
        (update.dnd_enabled, &mut settings.dnd_enabled),
        (
            update.quiet_hours_enabled,
            &mut settings.quiet_hours_enabled,
        ),
        (
            update.meeting_dnd_enabled,
            &mut settings.meeting_dnd_enabled,
        ),
        (update.ooo_notify_enabled, &mut settings.ooo_notify_enabled),
    ] {
        if let Some(value) = value {
            *field = value;
        }
    }
    if let Some(start) = &update.quiet_hours_start {
        settings.quiet_hours_start_minute = clock_time_to_minutes(start);
    }
    if let Some(end) = &update.quiet_hours_end {
        settings.quiet_hours_end_minute = clock_time_to_minutes(end);
    }
    if update.dnd_enabled.is_some() {
        settings.reconcile_dnd_timer(c.app().db.env().now());
    }
    // The classic form posts each switch as "1" or "0"; store what it stores.
    let inbox = update.inbox.map(|switches| {
        serde_json::Value::Object(
            switches
                .into_iter()
                .filter(|(key, _)| INBOX_KEYS.contains(&key.as_str()))
                .map(|(key, on)| (key, serde_json::Value::from(if on { "1" } else { "0" })))
                .collect(),
        )
    });
    let default_level = update.default_notification_level;
    let room_notification = update.room_notification;
    let room_mute = update.room_mute;
    let room_category_mute = update.room_category_mute;
    let workspace_category_mute = update.workspace_category_mute;
    let keywords = update.keyword_alerts;
    let message_sound = update.message_sound;
    let message_chime_volume = update.message_chime_volume;
    let viewer_is_admin = user.is_administrator();
    c.app()
        .db
        .write(move |tx| {
            settings.save_with_keywords(tx, keywords.as_deref())?;
            if default_level.is_some()
                || room_notification.is_some()
                || room_mute.is_some()
                || room_category_mute.is_some()
                || workspace_category_mute.is_some()
                || message_sound.is_some()
                || message_chime_volume.is_some()
            {
                let mut preferences =
                    campfire_db::models::notification_policy::NotificationPreferences::load(
                        tx.conn(),
                        id,
                    )?;
                if let Some(level) = default_level {
                    preferences.default_notification_level = stored_notification_level(level);
                }
                if message_sound.is_some() {
                    preferences.message_sound = message_sound;
                }
                if message_chime_volume.is_some() {
                    preferences.message_chime_volume = message_chime_volume;
                }
                if let Some(change) = room_notification {
                    Membership::find_by_room_and_user(tx.conn(), change.room_id, id)?
                        .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
                    preferences
                        .room_notification_levels
                        .insert(change.room_id, change.level.map(stored_notification_level));
                }
                if let Some(change) = room_mute {
                    Membership::find_by_room_and_user(tx.conn(), change.room_id, id)?
                        .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
                    apply_mute_duration(
                        &mut preferences.room_mute_until,
                        change.room_id,
                        change.duration,
                        tx.now(),
                    );
                }
                if let Some(change) = room_category_mute {
                    let clearing_existing = change.duration == api::RoomMuteDuration::Off
                        && preferences
                            .room_category_mute_until
                            .contains_key(&change.category_id);
                    if !clearing_existing {
                        campfire_db::RoomCategory::find_by_id(tx.conn(), change.category_id)?
                            .filter(|category| category.user_id == id)
                            .ok_or(campfire_db::Error::RecordNotFound("RoomCategory"))?;
                    }
                    apply_mute_duration(
                        &mut preferences.room_category_mute_until,
                        change.category_id,
                        change.duration,
                        tx.now(),
                    );
                }
                if let Some(change) = workspace_category_mute {
                    let clearing_existing = change.duration == api::RoomMuteDuration::Off
                        && preferences
                            .workspace_category_mute_until
                            .contains_key(&change.category_id);
                    if !clearing_existing {
                        campfire_db::WorkspaceCategory::find(tx.conn(), change.category_id)?;
                        if !viewer_is_admin {
                            let visible =
                                campfire_db::WorkspaceCategory::visible_rooms(tx.conn(), id)?
                                    .into_iter()
                                    .any(|room| {
                                        room.workspace_category_id == Some(change.category_id)
                                    });
                            if !visible {
                                return Err(campfire_db::Error::RecordNotFound(
                                    "WorkspaceCategory",
                                ));
                            }
                        }
                    }
                    apply_mute_duration(
                        &mut preferences.workspace_category_mute_until,
                        change.category_id,
                        change.duration,
                        tx.now(),
                    );
                }
                profile_settings::update(
                    tx,
                    id,
                    profile_settings::Changes {
                        inbox_preferences: Some(
                            serde_json::to_value(preferences).expect("notification preferences"),
                        ),
                        ..Default::default()
                    },
                )?;
            }
            if inbox.is_some() {
                profile_settings::update(
                    tx,
                    id,
                    profile_settings::Changes {
                        inbox_preferences: inbox,
                        ..profile_settings::Changes::default()
                    },
                )?;
            }
            profile_settings::bump_revision(tx, id)
        })
        .await
        .map_err(Error::internal)?;
    reply(c, id).await
}

fn active_mutes(
    mutes: &std::collections::BTreeMap<i64, Option<jiff::Timestamp>>,
    now: jiff::Timestamp,
) -> std::collections::BTreeMap<String, Option<String>> {
    mutes
        .iter()
        .filter(|(_, until)| until.is_none_or(|until| until > now))
        .map(|(id, until)| (id.to_string(), until.map(|until| until.to_string())))
        .collect()
}

fn apply_mute_duration(
    mutes: &mut std::collections::BTreeMap<i64, Option<jiff::Timestamp>>,
    target_id: i64,
    duration: api::RoomMuteDuration,
    now: campfire_db::Timestamp,
) {
    let seconds = match duration {
        api::RoomMuteDuration::Minutes15 => Some(15 * 60),
        api::RoomMuteDuration::Hour1 => Some(60 * 60),
        api::RoomMuteDuration::Hours8 => Some(8 * 60 * 60),
        api::RoomMuteDuration::Hours24 => Some(24 * 60 * 60),
        api::RoomMuteDuration::Forever | api::RoomMuteDuration::Off => None,
    };
    if duration == api::RoomMuteDuration::Off {
        mutes.remove(&target_id);
    } else {
        mutes.insert(
            target_id,
            seconds.map(|seconds| now.since(jiff::SignedDuration::from_secs(seconds)).jiff()),
        );
    }
}

async fn save_status(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let update: api::UpdateStatus = body(c).await?;
    let id = user.id;
    let mut settings = c
        .app()
        .db
        .read(move |conn| UserStatusSettings::find(conn, id))
        .await
        .map_err(db_error)?;
    let original = (
        settings.presence_setting.clone(),
        settings.custom_status_emoji.clone(),
        settings.custom_status_text.clone(),
        settings.custom_status_expires_at,
    );
    let now = c.app().db.env().now();
    if let Some(presence) = update.presence_setting {
        settings.presence_setting = match presence {
            api::PresenceSetting::Auto => "auto",
            api::PresenceSetting::Dnd => "dnd",
            api::PresenceSetting::Invisible => "invisible",
        }
        .into();
    }
    if let Some(emoji) = update.custom_status_emoji {
        settings.custom_status_emoji = Some(emoji);
    }
    if let Some(text) = update.custom_status_text {
        settings.custom_status_text = Some(text);
    }
    if let Some(expiry) = update.custom_status_expires_in {
        let preset = match expiry {
            api::StatusExpiry::Minutes30 => "minutes_30",
            api::StatusExpiry::Hour1 => "hour_1",
            api::StatusExpiry::Hours4 => "hours_4",
            api::StatusExpiry::Today => "today",
            api::StatusExpiry::Week => "week",
            api::StatusExpiry::Never => "never",
        };
        settings
            .set_custom_status_expires_in(preset, now)
            .map_err(Error::internal)?;
    }
    if let Some(on) = update.meeting_status_enabled {
        settings.meeting_status_enabled = on;
    }
    if let Some(on) = update.ooo_calendar_enabled {
        settings.ooo_calendar_enabled = on;
    }
    let present = |value: Option<String>| value.filter(|s| !campfire_richtext::ruby::is_blank(s));
    if update.clear_custom_status == Some(true) {
        settings.custom_status_emoji = None;
        settings.custom_status_text = None;
        settings.custom_status_expires_at = None;
    }
    if update.clear_ooo == Some(true) {
        settings.ooo_until = None;
        settings.ooo_note = None;
    } else if let Some(preset) = update.ooo_preset {
        let preset = match preset {
            api::OooPreset::Tomorrow => "tomorrow",
            api::OooPreset::Monday => "monday",
            api::OooPreset::Week => "week",
            api::OooPreset::Custom => "custom",
        };
        let end = settings
            .ooo_preset_until(preset, update.ooo_until_custom.as_deref(), now)
            .map_err(Error::internal)?;
        match end {
            Some(end) if end > now => {
                settings.ooo_until = Some(end);
                settings.ooo_note = present(update.ooo_note);
            }
            _ => {
                let mut errors = Errors::default();
                errors.add("ooo_until", "needs a future date and time");
                return Err(invalid(errors));
            }
        }
    } else if let Some(note) = update.ooo_note {
        settings.ooo_note = present(Some(note));
    }
    // `broadcast_status_change` checks only the status attributes.
    let changed = original
        != (
            settings.presence_setting.clone(),
            settings.custom_status_emoji.clone(),
            settings.custom_status_text.clone(),
            settings.custom_status_expires_at,
        );
    c.app()
        .db
        .write(move |tx| {
            settings.save_status(tx)?;
            if changed {
                settings.announce_badge(tx)?;
            }
            profile_settings::bump_revision(tx, id)
        })
        .await
        .map_err(Error::internal)?;
    reply(c, id).await
}

async fn create_dnd_allowance(c: &mut Ctx) -> Result {
    change_dnd_allowance(c, true).await
}

async fn destroy_dnd_allowance(c: &mut Ctx) -> Result {
    change_dnd_allowance(c, false).await
}

/// `users/dnd_allowances`: an active human other than the person.
async fn change_dnd_allowance(c: &mut Ctx, create: bool) -> Result {
    let owner = viewer(c).await?.id;
    let Some(target) = c.param_str("user_id").and_then(concerns::cast_integer) else {
        return Err(fail(c, not_found()));
    };
    let person = c
        .app()
        .db
        .read(move |conn| User::find_by_id(conn, target))
        .await
        .map_err(db_error)?
        .filter(|person| person.is_active() && !person.is_bot());
    let Some(person) = person else {
        return Err(fail(c, not_found()));
    };
    if person.id == owner {
        return Err(fail(c, validation("userId", "can't be you")));
    }
    let result = c
        .app()
        .db
        .write(move |tx| {
            if create {
                DndAllowedUser::find_or_create(tx, owner, target)?;
            } else {
                DndAllowedUser::remove(tx, owner, target)?;
            }
            profile_settings::bump_revision(tx, owner)
        })
        .await;
    if let Err(error) = result
        && !error.is_record_not_unique()
    {
        return Err(Error::internal(error));
    }
    reply(c, owner).await
}

/// The sessions page's headers: never cached.
async fn session_viewer(c: &mut Ctx) -> Result<User> {
    let user = viewer(c).await?;
    c.set_header("pragma", "no-cache");
    Ok(user)
}

async fn session_list(c: &mut Ctx, user: User, notice: Option<String>) -> Result {
    let current_id = current_session(c).map(|session| session.id);
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let timeout = c.app().config.admin_session_idle_timeout;
    let sessions = c
        .app()
        .db
        .read(move |conn| authentication::visible_sessions(conn, &user, timeout, now))
        .await
        .map_err(db_error)?;
    let list = api::SessionList {
        sessions: sessions
            .into_iter()
            .map(|session| api::SessionInfo {
                id: session.id,
                current: Some(session.id) == current_id,
                description: authentication::device_description(&session),
                ip_address: session.ip_address.clone(),
                last_active_at: time(session.last_active_at),
                created_at: time(session.created_at),
            })
            .collect(),
        notice,
    };
    c.json(StatusCode::OK, &list)
}

async fn index_sessions(c: &mut Ctx) -> Result {
    let user = session_viewer(c).await?;
    session_list(c, user, None).await
}

async fn destroy_session(c: &mut Ctx) -> Result {
    let user = session_viewer(c).await?;
    let id = concerns::ruby_to_i(c.param_str("id").unwrap_or(""));
    let user_id = user.id;
    let session = c
        .app()
        .db
        .read(move |conn| {
            Ok(Session::for_user(conn, user_id)?
                .into_iter()
                .find(|session| session.id == id))
        })
        .await
        .map_err(db_error)?;
    let Some(session) = session else {
        return Err(fail(c, not_found()));
    };
    if current_session(c).is_some_and(|current| current.id == id) {
        // Signing this browser out, as the classic page does: its push subscription goes too.
        if let Some(endpoint) = concerns::current_push_endpoint(c) {
            c.app()
                .db
                .write(move |tx| PushSubscription::destroy_by_endpoint(tx, user_id, &endpoint))
                .await
                .map_err(Error::internal)?;
        }
        concerns::terminate_current_session(c).await?;
        return Err(fail(
            c,
            api::ApiError::Unauthorized {
                message: "Signed out".into(),
            },
        ));
    }
    let context = audit_context(c)?;
    let revoker = user.clone();
    let push_endpoint = concerns::current_push_endpoint(c);
    let unsubscribed = c
        .app()
        .db
        .write(move |tx| {
            authentication::revoke_session(
                tx,
                &revoker,
                &session,
                push_endpoint.as_deref(),
                &context,
            )
        })
        .await
        .map_err(Error::internal)?;
    let notice = if unsubscribed > 0 {
        "Signed out that session. Your other devices may need notifications turned on again."
    } else {
        "Signed out that session."
    };
    session_list(c, user, Some(notice.into())).await
}

async fn destroy_other_sessions(c: &mut Ctx) -> Result {
    let user = session_viewer(c).await?;
    let Some(session_id) = current_session(c).map(|session| session.id) else {
        return Err(fail(c, not_found()));
    };
    let context = audit_context(c)?;
    let revoker = user.clone();
    let push_endpoint = concerns::current_push_endpoint(c);
    let count = c
        .app()
        .db
        .write(move |tx| {
            let current = CurrentBrowser {
                session_id: Some(session_id),
                push_endpoint: push_endpoint.as_deref(),
            };
            authentication::revoke_other_sessions(tx, &revoker, current, &context)
        })
        .await
        .map_err(Error::internal)?;
    let notice = match count {
        0 => "No other sessions to sign out.".to_string(),
        1 => "Signed out 1 other session.".to_string(),
        _ => format!("Signed out {count} other sessions."),
    };
    session_list(c, user, Some(notice)).await
}

async fn push_subscription_list(c: &mut Ctx, user_id: i64) -> Result {
    let subscriptions = c
        .app()
        .db
        .read(move |conn| PushSubscription::for_user(conn, user_id))
        .await
        .map_err(db_error)?;
    let list = api::PushSubscriptionList {
        push_subscriptions: subscriptions
            .iter()
            .map(|subscription| {
                let view = presenters::accounts::push_subscription(subscription);
                api::PushSubscriptionInfo {
                    id: view.id,
                    endpoint: view.endpoint,
                    browser: view.browser,
                    version: view.version,
                    platform: view.platform,
                }
            })
            .collect(),
    };
    c.json(StatusCode::OK, &list)
}

/// With `?expectedUserId=` naming anyone but the signed-in person (or not a whole number, or not
/// a single value at all) it 409s, so a tab still showing an earlier account learns that before
/// it changes this browser's subscription. Without it the list is answered as before.
async fn index_push_subscriptions(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    if c.param("expectedUserId")
        .is_some_and(|expected| !names_user(expected, user.id))
    {
        return Err(signed_in_as_someone_else(c));
    }
    push_subscription_list(c, user.id).await
}

/// Whether a query parameter is exactly the whole number `user_id`: a bare key, an array or a
/// hash names no one.
fn names_user(param: &Param, user_id: i64) -> bool {
    param
        .as_str()
        .is_some_and(|expected| expected.parse::<i64>() == Ok(user_id))
}

/// A push change from a tab that expected another account than the session's.
fn signed_in_as_someone_else(c: &mut Ctx) -> Error {
    fail(
        c,
        api::ApiError::Conflict {
            message: "Signed in as someone else.".into(),
        },
    )
}

async fn show_push_public_key(c: &mut Ctx) -> Result {
    human_viewer(c).await?;
    c.json(
        StatusCode::OK,
        &api::PushPublicKey {
            public_key: c.app().vapid_public_key(),
        },
    )
}

/// Run the classic controller: exact-key matches are revalidated and touched, and a changed
/// key creates a distinct row. With `replaceSubscriptionId` the save instead replaces that
/// saved row, and 404s without saving once it's gone. An `expectedUserId` naming someone other
/// than the signed-in person 409s before anything is saved. Its DNS guard, user agent, timestamps
/// and lack of side effects remain the classic ones.
async fn enroll_push_subscription(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    let input: api::CreatePushSubscription = body(c).await?;
    if input.expected_user_id.is_some_and(|id| id != user.id) {
        return Err(signed_in_as_someone_else(c));
    }
    let device_class = input.device_class.map(crate::dto::device_class);
    let params = [
        ("endpoint".into(), Param::Str(input.endpoint)),
        ("p256dh_key".into(), Param::Str(input.p256dh_key)),
        ("auth_key".into(), Param::Str(input.auth_key)),
    ]
    .into_iter()
    .collect();
    c.params.insert("push_subscription", Param::Hash(params));
    let response = match input.replace_subscription_id {
        Some(replaced_id) => {
            push_subscriptions::replace_for_device(c, user.id, device_class, replaced_id).await?
        }
        None => push_subscriptions::enroll_for_device(c, user.id, device_class).await?,
    };
    if response.status == StatusCode::NOT_FOUND {
        return Err(fail(c, not_found()));
    }
    if response.status == StatusCode::UNPROCESSABLE_ENTITY {
        return Err(fail(
            c,
            validation("endpoint", "was rejected by the push service validation"),
        ));
    }
    push_subscription_list(c, user.id).await
}

/// `@push_subscriptions.destroy_by(id: params[:id])`: someone else's or a gone one is a no-op.
async fn destroy_push_subscription(c: &mut Ctx) -> Result {
    let user_id = human_viewer(c).await?.id;
    if let Some(id) = c.param_str("id").and_then(concerns::cast_integer) {
        c.app()
            .db
            .write(move |tx| match PushSubscription::find(tx.conn(), id) {
                Ok(subscription) if subscription.user_id == user_id => subscription.destroy(tx),
                Ok(_) | Err(campfire_db::Error::RecordNotFound(_)) => Ok(()),
                Err(error) => Err(error),
            })
            .await
            .map_err(Error::internal)?;
    }
    push_subscription_list(c, user_id).await
}

/// The shared settings reader also owns the integration connection presenters.
async fn integration_reply(
    c: &mut Ctx,
    id: i64,
    change: std::result::Result<String, String>,
) -> Result {
    let notice = change.map_err(|alert| crate::admin::refusal(c, &alert))?;
    let integrations = integrations(c, id).await?;
    c.json(
        StatusCode::OK,
        &api::IntegrationChange {
            integrations,
            notice,
        },
    )
}

async fn link_github(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    crate::admin::require_sudo(c).await?;
    let token: api::IntegrationToken = body(c).await?;
    let id = user.id;
    let change = github::connections::connect_token(c, user, &token.access_token, false).await?;
    integration_reply(c, id, change).await
}

async fn unlink_github(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    crate::admin::require_sudo(c).await?;
    let id = user.id;
    let notice = github::connections::disconnect_user(c, user, false).await?;
    integration_reply(c, id, Ok(notice)).await
}

async fn link_fizzy(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    crate::admin::require_sudo(c).await?;
    let token: api::IntegrationToken = body(c).await?;
    let id = user.id;
    let change = fizzy_connections::connect_token(c, user, &token.access_token).await?;
    integration_reply(c, id, change).await
}

async fn unlink_fizzy(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    crate::admin::require_sudo(c).await?;
    let id = user.id;
    let notice = fizzy_connections::disconnect_user(c, user).await?;
    integration_reply(c, id, Ok(notice)).await
}

async fn require_google_connection(c: &mut Ctx) -> Result<User> {
    let user = viewer(c).await?;
    google_connections::configured(c).map_err(|error| match error {
        Error::Status(StatusCode::NOT_FOUND) => Error::NotFound,
        error => error,
    })?;
    crate::admin::require_sudo(c).await?;
    Ok(user)
}

#[derive(serde::Deserialize)]
struct GoogleConnect {
    #[serde(default)]
    features: Vec<String>,
}

async fn start_google_connection(c: &mut Ctx) -> Result {
    require_google_connection(c).await?;
    let request: GoogleConnect = body(c).await?;
    let drive = request.features.iter().any(|feature| feature == "drive");
    let location = google_connections::start_connection(c, drive);
    c.no_store();
    c.json(
        StatusCode::OK,
        &api::AuthResponse::Navigate {
            location,
            push_subscription_removed: None,
            push_subscription_owner_id: None,
        },
    )
}

async fn unlink_google(c: &mut Ctx) -> Result {
    let user = require_google_connection(c).await?;
    let id = user.id;
    let notice = google_connections::disconnect_user(c, user).await?;
    integration_reply(c, id, Ok(notice)).await
}

/// Adapt the already-worded classic panel; both transports use the same reader.
async fn account_two_factor(c: &Ctx, user: &User) -> Result<api::TwoFactorSettings> {
    let id = user.id;
    let now = c.now();
    let google = c.app().two_factor.google().is_some();
    let data = c
        .app()
        .db
        .read(move |conn| presenters::accounts::profile_two_factor(conn, id, now, google))
        .await
        .map_err(Error::internal)?;
    Ok(api::TwoFactorSettings {
        confirmed_at: data
            .confirmed_at
            .map(|at| time(campfire_db::Timestamp::from_jiff(at))),
        google: data.google,
        has_password: presenters::accounts::profile_has_password(user),
        devices: data
            .devices
            .iter()
            .map(|device| api::RememberedDevice {
                id: device.id,
                description: campfire_presentation::two_factor::device_description(device),
                ip_address: device.ip_address.clone(),
                last_used_at: device
                    .last_used_at
                    .map(|at| time(campfire_db::Timestamp::from_jiff(at))),
            })
            .collect(),
    })
}

fn account_membership(
    row: campfire_presentation::users::ProfileMembership,
) -> Result<api::RoomMembershipRow> {
    // The presenter supplies the classic involvement name. A missing one (NULL, which the classic
    // row shows as "") stays `None`: no mention reaches it, so it isn't `mentions`.
    let involvement = if row.involvement.is_empty() {
        None
    } else {
        Some(
            serde_json::from_value(serde_json::Value::String(row.involvement))
                .map_err(Error::internal)?,
        )
    };
    Ok(api::RoomMembershipRow {
        room_id: row.room_id,
        name: row.room_display_name,
        involvement,
        direct: row.direct,
    })
}

/// The signed-in person for the account panels and their writes: people only. A bot's session
/// gets no sign-in link, backup codes or test push (`deny_bots` turns away bot keys alone).
async fn human_viewer(c: &mut Ctx) -> Result<User> {
    let user = viewer(c).await?;
    if user.is_bot() {
        return Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Not allowed".into(),
            },
        ));
    }
    Ok(user)
}

/// The link that signs `user` in on another device, made by them or by an administrator, with its
/// QR code. A session that has ended since it asked gets none: the link names the sign-outs so far.
pub(crate) async fn transfer_link(
    c: &mut Ctx,
    issuer: &User,
    user: &User,
) -> Result<api::SignInLink> {
    let (issuer, user) = (issuer.clone(), user.clone());
    let session_id = current_session(c).map(|session| session.id);
    let secrets = c.app().secrets.clone();
    let now = c.app().db.env().now();
    #[cfg(feature = "test-support")]
    crate::test_hooks::before_sign_in_link(c.app().db.path(), issuer.id).await;
    let transfer = c
        .app()
        .db
        .read_snapshot(move |conn| {
            Session::exists(conn, session_id)?
                .then(|| transfer_links::generate(conn, &secrets, &issuer, &user, now))
                .transpose()
        })
        .await
        .map_err(Error::internal)?;
    let Some(transfer) = transfer else {
        return campfire_kit::halt(c.head(StatusCode::UNAUTHORIZED));
    };
    let transfer_url = c.url_for(&campfire_routes::session_transfer(&transfer));
    let transfer_qr_svg = qr_code::transfer_svg(&transfer_url).ok_or_else(|| {
        Error::internal(std::io::Error::other(
            "the sign-in link doesn't fit a QR code",
        ))
    })?;
    Ok(api::SignInLink {
        transfer_url,
        transfer_qr_svg,
    })
}

async fn show_account(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    two_factor::no_store(c);
    let owner = user.clone();
    let (direct, shared) = c
        .app()
        .db
        .read(move |conn| presenters::accounts::profile_memberships(conn, &owner))
        .await
        .map_err(Error::internal)?;
    let two_factor = account_two_factor(c, &user).await?;
    let link = transfer_link(c, &user, &user).await?;
    let settings = api::AccountSettings {
        shared_rooms: shared
            .into_iter()
            .map(account_membership)
            .collect::<Result<_>>()?,
        direct_rooms: direct
            .into_iter()
            .map(account_membership)
            .collect::<Result<_>>()?,
        two_factor,
        transfer_url: link.transfer_url,
        transfer_qr_svg: link.transfer_qr_svg,
    };
    c.json(StatusCode::OK, &settings)
}

/// Blank JSON confirmation has exactly the classic form's Google-session semantics.
fn reauth(value: &api::Reauthentication) -> Option<&str> {
    campfire_kit::Param::Str(value.reauth.clone())
        .is_present()
        .then_some(value.reauth.as_str())
}

async fn two_factor_reply(
    c: &mut Ctx,
    user: &User,
    outcome: two_factor::ManagementOutcome,
) -> Result {
    use two_factor::ManagementOutcome;
    match outcome {
        ManagementOutcome::Codes(codes) => c.json(StatusCode::OK, &api::BackupCodes { codes }),
        ManagementOutcome::Notice(notice) => {
            let two_factor = account_two_factor(c, user).await?;
            c.json(
                StatusCode::OK,
                &api::TwoFactorChange {
                    notice: notice.into(),
                    two_factor,
                },
            )
        }
        ManagementOutcome::Alert(alert) => Err(crate::admin::refusal(c, alert)),
        ManagementOutcome::RateLimited => Err(fail(
            c,
            api::ApiError::RateLimited {
                message: two_factor::RATE_ALERT.into(),
                retry_after: 0,
            },
        )),
        ManagementOutcome::NotEnabled => Err(fail(
            c,
            api::ApiError::Conflict {
                message: "Set up two-step sign-in first.".into(),
            },
        )),
        ManagementOutcome::NotHuman => Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Not allowed".into(),
            },
        )),
    }
}

async fn regenerate_backup_codes(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    let input: api::Reauthentication = body(c).await?;
    let outcome = two_factor::regenerate_backup_codes(c, user.clone(), reauth(&input)).await?;
    two_factor_reply(c, &user, outcome).await
}

async fn destroy_two_factor(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    let input: api::Reauthentication = body(c).await?;
    let outcome = two_factor::disable_two_factor(c, user.clone(), reauth(&input)).await?;
    two_factor_reply(c, &user, outcome).await
}

async fn destroy_device(c: &mut Ctx) -> Result {
    destroy_devices(c, false).await
}

async fn destroy_all_devices(c: &mut Ctx) -> Result {
    destroy_devices(c, true).await
}

async fn destroy_devices(c: &mut Ctx, all: bool) -> Result {
    let user = human_viewer(c).await?;
    let input: api::Reauthentication = body(c).await?;
    let id = c.param_str("id").and_then(concerns::cast_integer);
    let outcome = two_factor::forget_devices(c, user.clone(), reauth(&input), id, all).await?;
    two_factor_reply(c, &user, outcome).await
}

async fn create_test_push(c: &mut Ctx) -> Result {
    let user = human_viewer(c).await?;
    let id = c
        .param_str("id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)?;
    test_notifications::enqueue(c, user.id, id).await?;
    Ok(c.head(StatusCode::NO_CONTENT))
}
