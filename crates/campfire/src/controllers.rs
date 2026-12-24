//! Ordered routes for server-rendered pages, historic redirects, media and integrations.
//!
//! Axum only sees one catch-all route; [`dispatch`] then picks the *first* route in table order
//! whose verb and pattern match, exactly as Rails does. That matters: `GET /rooms/opens` is
//! `rooms#show` with `id: "opens"` because `resources :rooms` is drawn before
//! `namespace :rooms`. Patterns use Rails syntax: `:param` matches `[^/.?]+`, `*glob` matches
//! lazily, and `(.:format)` is the optional format suffix (so `/rooms/1.json` sets
//! `params[:format]`). Path params are percent-decoded and merged over query and body params,
//! together with `controller` and `action`.
//!
//! Every row in `campfire_routes::TABLE` maps to an action here. The recorded Rails
//! routes pin the order, path parameters and defaults for the retained endpoints.

use std::sync::{Arc, LazyLock};

use campfire_kit::{Ctx, Error, Method, Param, ParamMap, Result, StatusCode};
use campfire_routes::TableRoute;
use futures_util::future::BoxFuture;
use regex::Regex;

use crate::active_storage;

// Controller modules (one per Rails controller namespace), plus the presenters that map rows to
// view models. Controller agents add their `pub mod` lines here.
pub mod accounts;
pub mod activity_items;
pub mod agent_approvals;
pub mod agents;
pub mod autocompletable;
pub mod channel_thread_messages;
pub mod channel_threads;
pub mod csp_reports;
pub mod embeds;
pub mod first_runs;
pub mod fizzy_connections;
pub mod fizzy_message_cards;
pub mod github;
pub mod google_calendar;
pub mod google_connections;
pub mod google_drive;
pub mod google_sign_in;
#[cfg(test)]
pub(crate) mod message_features;

#[cfg(test)]
pub(crate) mod message_forwards_tests;
pub mod messages;
pub mod presenters {
    pub(crate) use campfire_runtime::presenters::*;

    #[cfg(test)]
    pub(crate) mod sql_probe;
    #[cfg(test)]
    pub mod test_support;
    #[cfg(test)]
    pub(crate) mod accounts {
        pub(crate) use campfire_runtime::presenters::accounts::*;
        mod tests;
    }
    #[cfg(test)]
    pub(crate) mod agent_payload {
        pub(crate) use campfire_runtime::presenters::agent_payload::*;
        mod callback_tests;
        mod finalization_tests;
        mod live_tests;
        mod reference_callback_tests;
        mod tests;
    }
    #[cfg(test)]
    pub(crate) mod attachments {
        pub(crate) use campfire_runtime::presenters::attachments::*;
        mod avatar_logo_tests;
        mod tests;
    }
    #[cfg(test)]
    pub(crate) mod link_embeds {
        pub(crate) use campfire_runtime::presenters::link_embeds::*;
        mod linkedin_tests;
        mod tests;
    }
    #[cfg(test)]
    pub(crate) mod message_payload {
        pub(crate) use campfire_runtime::presenters::message_payload::*;
        mod unicode_tests;
    }
    #[cfg(test)]
    pub(crate) mod twitter_cards {

        mod tests;
    }
}
#[cfg(test)]
mod activity_domain_tests;
#[cfg(test)]
mod human_work_tests;
pub mod internal_huddle;
#[cfg(test)]
mod internal_huddle_declaration_tests;
#[cfg(test)]
mod internal_huddle_tests;
pub mod navigation;
pub mod public_pages;
pub mod pwa;
pub mod qr_code;

pub mod rooms;

pub mod sessions;
pub mod slack;
pub mod spa;
pub mod sudos;

pub mod two_factor;
pub mod users;
pub mod work_threads;
pub mod workspace_icons;

#[cfg(test)]
mod agent_event_stream_tests;
#[cfg(test)]
mod agent_http_tests;
#[cfg(test)]
mod agent_mcp_tests;
#[cfg(test)]
mod agent_swarm_tests;
#[cfg(test)]
mod body_limit_tests;
#[cfg(test)]
mod mcp_event_tests;
#[cfg(test)]
mod oauth_data_tests;
#[cfg(test)]
mod personal_agent_grant_admin_tests;
#[cfg(test)]
mod personal_agent_owner_ceiling_tests;
#[cfg(test)]
mod personal_agent_tests;
#[cfg(test)]
mod writer_use_tests;

/// Anything that can serve a route: every `async fn(&mut Ctx) -> Result` qualifies.
pub trait Action: Send + Sync + 'static {
    fn call<'a>(&'a self, c: &'a mut Ctx) -> BoxFuture<'a, Result>;
}

impl<F> Action for F
where
    F: for<'a> campfire_kit::ActionFn<'a>,
{
    fn call<'a>(&'a self, c: &'a mut Ctx) -> BoxFuture<'a, Result> {
        Box::pin(campfire_kit::ActionFn::call(self, c))
    }
}

pub struct Route {
    pub verb: Method,
    /// The Rails path spec, e.g. `/rooms/:room_id/messages(.:format)`. Compiled into `regex`; kept
    /// for the test that compares the table with `bin/rails routes`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub pattern: &'static str,
    /// `controller#action`, as `bin/rails routes` prints it.
    pub endpoint: &'static str,
    pub defaults: &'static [(&'static str, &'static str)],
    action: Arc<dyn Action>,
    regex: Regex,
    names: Vec<String>,
}

impl Route {
    fn new(spec: &'static TableRoute, action: Arc<dyn Action>) -> Self {
        let (regex, names) = compile(spec.spec);
        let verb = Method::from_bytes(spec.verb.as_bytes()).expect("a route verb");
        Self {
            verb,
            pattern: spec.spec,
            endpoint: spec.endpoint,
            defaults: spec.defaults,
            action,
            regex,
            names,
        }
    }

    pub fn controller(&self) -> &'static str {
        self.endpoint
            .split_once('#')
            .map_or(self.endpoint, |(controller, _)| controller)
    }

    pub fn action_name(&self) -> &'static str {
        self.endpoint
            .split_once('#')
            .map_or("", |(_, action)| action)
    }
}

pub use crate::concerns::MatchedRoute;

/// Every route, in `config/routes.rb` order.
pub fn routes() -> &'static [Route] {
    &ROUTES
}

static ROUTES: LazyLock<Vec<Route>> = LazyLock::new(|| {
    campfire_routes::TABLE
        .iter()
        .map(|spec| Route::new(spec, handler(spec.endpoint)))
        .collect()
});

fn arc(action: impl Action) -> Arc<dyn Action> {
    Arc::new(action)
}

fn handler(endpoint: &str) -> Arc<dyn Action> {
    match endpoint {
        "users/profiles#edit" => arc(users::profiles::edit),
        "rooms/settings#show" => arc(rooms::settings::show),
        "accounts#edit"
        | "accounts/users#index"
        | "accounts/bots#edit"
        | "accounts/bots#index"
        | "accounts/bots#new"
        | "accounts/bots/credentials#index"
        | "accounts/bots/grants#index"
        | "accounts/custom_styles#edit"
        | "accounts/icons#index"
        | "accounts/integrations_health#show"
        | "agents/directory#index"
        | "channel_threads#content"
        | "channel_threads#new"
        | "rooms#show"
        | "rooms/board_automations#show"
        | "rooms/boards#edit"
        | "rooms/boards#new"
        | "rooms/closeds#edit"
        | "rooms/closeds#new"
        | "rooms/directs#edit"
        | "rooms/directs#new"
        | "rooms/files#index"
        | "rooms/involvements#show"
        | "rooms/opens#edit"
        | "rooms/opens#new"
        | "rooms/pins#index"
        | "rooms/stages#edit"
        | "rooms/stages#new"
        | "rooms/voices#edit"
        | "rooms/voices#new"
        | "saved_items#index"
        | "scheduled_messages#index"
        | "searches#index"
        | "users#index"
        | "users#show"
        | "users/cards#show"
        | "users/push_subscriptions#index"
        | "users/sessions#index"
        | "users/sidebars#show"
        | "users/statuses#edit"
        | "welcome#show"
        | "work_threads#new_handoff" => arc(navigation::page),
        "agents/approvals#for_agent" | "agents/events#ledger" => arc(navigation::agent_history),
        "github/pull_request_write_actions#show"
        | "rooms/message_links#show"
        | "rooms/github/pull_request_cards#show"
        | "rooms/fizzy/cards#show" => arc(navigation::record),
        "rooms/opens#show" | "rooms/closeds#show" | "rooms/directs#show" | "rooms/boards#show"
        | "rooms/voices#show" | "rooms/stages#show" => arc(navigation::typed_room),
        "accounts/audit_logs#show" => arc(accounts::audit_logs::show),
        "rooms/refreshes#show" => arc(navigation::refresh),
        "rooms#index"
        | "rooms/opens#index"
        | "rooms/closeds#index"
        | "rooms/directs#index"
        | "rooms/boards#index"
        | "rooms/voices#index"
        | "rooms/stages#index" => arc(navigation::room_index),

        "rooms/huddles#show" => arc(rooms::huddles::show),
        "rooms/huddles#create" => arc(rooms::huddles::create),
        "rooms/huddles#participants" => arc(rooms::huddles::participants),
        "rooms/huddles#leave" => arc(rooms::huddles::leave),
        "users/huddle_presence#show" => arc(rooms::huddles::presence),
        "rooms/stage/roles#update" => arc(rooms::stage_participation::role),
        "rooms/stage/hands#create" => arc(rooms::stage_participation::raise),
        "rooms/stage/hands#destroy" => arc(rooms::stage_participation::lower),
        "rooms/stage/streams#create" => arc(rooms::stage_streams::create),
        "rooms/stage/streams#destroy" => arc(rooms::stage_streams::destroy),
        "rooms/call_moderation#mute" => arc(rooms::call_moderation::mute),
        "rooms/call_moderation#unmute" => arc(rooms::call_moderation::unmute),
        "rooms/call_moderation#disconnect" => arc(rooms::call_moderation::disconnect),
        "internal/huddle#authorize" => arc(internal_huddle::authorize),
        "internal/huddle#show" => arc(internal_huddle::show),
        "internal/huddle#left" => arc(internal_huddle::left),
        "public_pages#about" => arc(public_pages::about),
        "public_pages#privacy" => arc(public_pages::privacy),
        "public_pages#terms" => arc(public_pages::terms),
        "first_runs#show" => arc(first_runs::show),
        "first_runs#create" => arc(first_runs::create),
        "sessions/transfers#show" => arc(sessions::transfers::show),
        "sessions/transfers#update" => arc(sessions::transfers::update),
        "google/drive_files#index" => arc(google_drive::index),
        "google/drive_files#show" => arc(google_drive::show),
        "rooms/drive_recipients#index" => arc(google_drive::recipients),
        "rooms/drive_recipients#validate" => arc(google_drive::validate_recipients),
        "google/connections#connect" => arc(google_connections::connect),
        "google/connections#callback" => arc(google_connections::callback),
        "google/connections#destroy" => arc(google_connections::destroy),
        "sessions/google#create" => arc(google_sign_in::create),
        "sessions/google#callback" => arc(google_sign_in::callback),
        "users/google_sign_in_links#create" => arc(google_sign_in::link),
        "accounts/users/google_links#create" => arc(google_sign_in::admin_allow),
        "accounts/users/google_links#destroy" => arc(google_sign_in::admin_unlink),
        "sessions#new" => arc(sessions::new),
        "sessions#create" => arc(sessions::create),
        "sessions#destroy" => arc(sessions::destroy),
        "agents/github/pull_request_actions#create" => arc(github::agent_actions::create),
        "github/pull_request_comments#create" => arc(github::writes::comment),
        "github/pull_request_reviews#create" => arc(github::writes::review),
        "github/pull_request_review_requests#create" => arc(github::writes::review_request),
        "github/pull_request_threads#create" => arc(github::discussions::create),
        "accounts/slack_imports#show" => arc(navigation::page),
        "accounts/slack_imports#update" => arc(slack::setup::update),
        "accounts/slack_imports#destroy" => arc(slack::setup::destroy),
        "slack/oauth#start" => arc(slack::start),
        "slack/oauth#callback" => arc(slack::callback),
        "accounts/slack_import_runs#index" => arc(navigation::page),
        "accounts/slack_import_runs#create" => arc(slack::runs::admin_create),
        "accounts/slack_import_runs#show" => arc(navigation::page),
        "accounts/slack_import_runs#status" => arc(navigation::page),
        "accounts/slack_import_runs#plan" => arc(navigation::page),
        "accounts/slack_import_runs#start_import" => arc(slack::runs::start_import),
        "accounts/slack_import_runs#catch_up" => arc(slack::runs::catch_up),
        "accounts/slack_import_runs#cancel" => arc(slack::runs::admin_cancel),
        "accounts/slack_import_runs#undo" => arc(slack::runs::admin_undo),
        "slack/imports#index" => arc(navigation::page),
        "slack/imports#create" => arc(slack::runs::personal_create),
        "slack/imports#show" => arc(navigation::page),
        "slack/imports#status" => arc(navigation::page),
        "slack/imports#cancel" => arc(slack::runs::personal_cancel),
        "slack/imports#undo" => arc(slack::runs::personal_undo),
        "slack/connections#destroy" => arc(slack::disconnect),
        "github/connections#create" => arc(github::connections::create),
        "github/connections#destroy" => arc(github::connections::destroy),
        "github/app_connections#connect" => arc(github::connections::connect),
        "github/app_connections#callback" => arc(github::connections::callback),
        "github/webhooks#create" => arc(github::webhooks::create),
        "rooms/github_subscriptions#create" => arc(github::subscriptions::create),
        "rooms/github_subscriptions#update" => arc(github::subscriptions::update),
        "rooms/github_subscriptions#destroy" => arc(github::subscriptions::destroy),
        "fizzy/connections#create" => arc(fizzy_connections::create),
        "fizzy/connections#destroy" => arc(fizzy_connections::destroy),
        "rooms/fizzy/message_cards#new" => arc(navigation::page),
        "rooms/fizzy/message_cards#create" => arc(fizzy_message_cards::create),
        "two_factor/reauthentications#create" => arc(two_factor::reauthentication_create),
        "two_factor/challenges#show" => arc(two_factor::challenge_show),
        "two_factor/challenges#create" => arc(two_factor::challenge_create),
        "two_factor/backup_codes#create" => arc(two_factor::backup_create),
        "two_factor/remembered_devices#destroy" => arc(two_factor::device_destroy),
        "two_factor/remembered_devices#destroy_all" => arc(two_factor::device_destroy_all),
        "two_factor/setups#destroy" => arc(two_factor::setup_destroy),
        "two_factor/setups#show" => arc(two_factor::setup_show),
        "two_factor/setups#create" => arc(two_factor::setup_create),
        "sudos#new" => arc(sudos::new),
        "sudos#create" => arc(sudos::create),
        "sudos#google" => arc(sudos::google),
        "content_security_policy_reports#create" => arc(csp_reports::create),

        "agent_approvals#update" => arc(agent_approvals::update),

        "accounts/bots/github_connections#create" => {
            arc(accounts::bots::github_connections::create)
        }
        "accounts/bots/github_connections#destroy" => {
            arc(accounts::bots::github_connections::destroy)
        }

        "activity_items#index" => arc(activity_items::index),

        "accounts/icons#create" => arc(accounts::icons::create),
        "accounts/icons#destroy" => arc(accounts::icons::destroy),
        "workspace_icons#show" => arc(workspace_icons::show),
        "accounts/logos#show" => arc(accounts::logos::show),
        "accounts/logos#destroy" => arc(accounts::logos::destroy),

        "users#new" => arc(users::new),

        "users#create" => arc(users::create),
        "qr_code#show" => arc(qr_code::show),
        "users/avatars#show" => arc(users::avatars::show),
        "users/avatars#destroy" => arc(users::avatars::destroy),

        "users/profiles#show" => arc(navigation::page),

        "users/tours#update" => arc(users::tours::update),

        "accounts/users/two_factor_resets#create" => {
            arc(accounts::users::two_factor_resets::create)
        }

        "rooms/slash_commands#create" => arc(rooms::slash_commands::create),

        "autocompletable/slash_commands#index" => arc(autocompletable::slash_commands::index),

        "rooms/polls#show" => arc(rooms::polls::show),

        "messages#index" => arc(messages::index),

        "messages#edit" => arc(navigation::page),
        "messages#show" => arc(navigation::page),

        "channel_threads#index" => arc(channel_threads::index),
        "channel_threads#show" => arc(channel_threads::show),

        "work_threads#index" => arc(work_threads::index),
        "threads/work/handoffs#new" => arc(navigation::page),

        "threads/work/links#index" => arc(navigation::page),

        "channel_thread_messages#index" => arc(channel_thread_messages::index),
        "channel_thread_messages#show" => arc(channel_thread_messages::show),

        "messages/boosts/by_bots#create" => arc(messages::boosts::by_bots::create),
        "messages/boosts/by_bots#destroy" => arc(messages::boosts::by_bots::destroy),
        "agents/contexts#show" => arc(agents::pending::contexts_show),
        "agents/dms#create" => arc(agents::pending::dms_create),
        "agents/messages#create" => arc(agents::pending::messages_create),
        "agents/streaming_messages#create" => arc(agents::pending::streaming_messages_create),
        "agents/streaming_messages#update" => arc(agents::pending::streaming_messages_update),
        "agents/streaming_messages#finalize" => arc(agents::pending::streaming_messages_finalize),
        "agents/pins#create" => arc(agents::pending::pins_create),
        "agents/pins#destroy" => arc(agents::pending::pins_destroy),
        "agents/polls#create" => arc(agents::pending::polls_create),
        "agents/polls#show" => arc(agents::pending::polls_show),
        "agents/posts#index" => arc(agents::pending::posts_index),
        "agents/posts#create" => arc(agents::pending::posts_create),
        "agents/work#index" => arc(agents::pending::work_index),
        "agents/work#show" => arc(agents::pending::work_show),
        "agents/work#update" => arc(agents::pending::work_update),
        "agents/work#result" => arc(agents::pending::work_result),
        "agents/work#handoff" => arc(agents::pending::work_handoff),
        "agents/fizzy/boards#index" => arc(agents::integrations::fizzy_boards),
        "agents/fizzy/boards#show" => arc(agents::integrations::fizzy_board),
        "agents/fizzy/cards#search" => arc(agents::integrations::fizzy_search),
        "agents/fizzy/cards#show" => arc(agents::integrations::fizzy_card),
        "agents/fizzy/card_actions#create" => arc(agents::integrations::fizzy_action),
        "agents/approvals#index" => arc(agents::approvals::index),
        "agents/approvals#show" => arc(agents::approvals::show),
        "agents/approvals#create" => arc(agents::approvals::create),
        "agents/approvals#destroy" => arc(agents::approvals::destroy),
        "agents/events#index" => arc(agents::events),
        "agents#me" => arc(agents::me),
        "agents#update" => arc(agents::update_me),
        "agents/mcp#create" => arc(agents::mcp::create),
        "agents/mcp#method_not_allowed" => arc(agents::mcp::method_not_allowed),
        "agents/events#ack" => arc(agents::ack),
        "agents/steps#create" => arc(agents::create_step),
        "agents/steps#update" => arc(agents::update_step),
        "agents/slash_commands#create" => arc(agents::register_command),
        "agents/slash_commands#destroy" => arc(agents::unregister_command),
        "messages/by_bots#index" => arc(messages::by_bots::index),
        "messages/by_bots#create" => arc(messages::by_bots::create),
        "messages/by_bots#update" => arc(messages::by_bots::update),
        "messages/by_bots#destroy" => arc(messages::by_bots::destroy),
        "messages/boosts#index" => arc(navigation::page),

        "messages/boosts#new" => arc(navigation::page),

        "rooms/events#index" => arc(navigation::page),
        "rooms/events#show" => arc(navigation::page),
        "rooms/events#new" => arc(navigation::page),

        "rooms/events#edit" => arc(navigation::page),

        "rooms/events/attendances#show" => arc(navigation::page),

        "rooms/inbound_email_addresses#create" => arc(rooms::inbound_email_addresses::create),

        // The live router also binds this as an unparsed API webhook (app.rs).
        "google/calendar_notifications#create" => arc(google_calendar::notifications),
        "rooms/boards/automations#show" => arc(navigation::page),

        "embeds/images#show" => arc(embeds::show),

        "pwa#manifest" => arc(pwa::manifest),
        "pwa#service_worker" => arc(pwa::service_worker),
        "rails/health#show" => arc(health::show),
        "action_mailbox/ingresses/relay/inbound_emails#create" => arc(crate::mail::relay),

        "active_storage/blobs/redirect#show" => arc(active_storage::blobs_redirect),
        "active_storage/blobs/proxy#show" => arc(active_storage::blobs_proxy),
        "active_storage/representations/redirect#show" => {
            arc(active_storage::representations_redirect)
        }
        "active_storage/representations/proxy#show" => arc(active_storage::representations_proxy),
        "active_storage/disk#show" => arc(active_storage::disk_show),
        "active_storage/disk#update" => arc(active_storage::disk_update),
        "active_storage/direct_uploads#create" => arc(active_storage::direct_uploads_create),
        _ => panic!("missing handler for {endpoint}"),
    }
}

/// The single Axum entry point: find the route, install its path params, run its action.
pub async fn dispatch(c: &mut Ctx) -> Result {
    let path = normalize_path(c.request.path());
    let Some((route, path_params)) = recognize(&c.request.method, &path)? else {
        return Err(Error::NotFound);
    };
    install_path_params(c, path_params);
    c.set_current(MatchedRoute {
        endpoint: route.endpoint,
    });
    route.action.call(c).await
}

/// The first route matching `method` and the normalized `path`, with its path parameters
/// (defaults, then captures, then `controller`/`action`). HEAD requests match GET routes.
pub fn recognize(method: &Method, path: &str) -> Result<Option<(&'static Route, ParamMap)>> {
    let verb = if *method == Method::HEAD {
        &Method::GET
    } else {
        method
    };
    // Retired paths must not match record IDs and redirect guests to sign in.
    let page = path.strip_suffix(".html").unwrap_or(path);
    if matches!(page, "/rooms/new" | "/messages/new" | "/users/presence")
        || matches!(
            page.strip_prefix("/rooms/")
                .and_then(|rest| rest.split_once('/')),
            Some((_, "messages/new"))
        )
    {
        return Ok(None);
    }
    // Collection bookmarks take precedence over the generic /rooms/:id path.
    let collections = routes().iter().filter(|route| {
        matches!(
            route.endpoint,
            "rooms/opens#index"
                | "rooms/closeds#index"
                | "rooms/directs#index"
                | "rooms/boards#index"
                | "rooms/voices#index"
                | "rooms/stages#index"
        )
    });
    for route in collections.chain(routes().iter()) {
        if route.verb != *verb {
            continue;
        }
        let Some(captures) = route.regex.captures(path) else {
            continue;
        };
        let mut params = ParamMap::new();
        for (name, value) in route.defaults {
            params.insert(*name, Param::Str(value.to_string()));
        }
        for (i, name) in route.names.iter().enumerate() {
            if let Some(value) = captures.get(i + 1) {
                params.insert(name.clone(), Param::Str(unescape_uri(value.as_str())?));
            }
        }
        params.insert("controller", Param::Str(route.controller().to_string()));
        params.insert("action", Param::Str(route.action_name().to_string()));
        return Ok(Some((route, params)));
    }
    Ok(None)
}

/// `params` is body params, then query params, then path params (`request.parameters`).
fn install_path_params(c: &mut Ctx, path_params: ParamMap) {
    let mut params = c.request_params.clone();
    params.merge(&c.query_params);
    params.merge(&path_params);
    c.params = params;
    c.path_params = path_params;
}

pub use campfire_runtime::navigation::normalize_path;

/// `Journey::Router::Utils.unescape_uri`, then Rails' check that the parameter is valid UTF-8
/// (`ActionController::BadRequest` otherwise).
fn unescape_uri(value: &str) -> Result<String> {
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(value).collect();
    String::from_utf8(bytes)
        .map_err(|_| Error::BadRequest("Invalid path parameters: Invalid encoding".into()))
}

/// A Journey path spec as an anchored regex, plus its parameter names in order.
fn compile(pattern: &str) -> (Regex, Vec<String>) {
    let mut regex = String::from("^");
    let mut names = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' => regex.push_str("(?:"),
            ')' => regex.push_str(")?"),
            ':' | '*' => {
                let mut name = String::new();
                while let Some(&n) = chars
                    .peek()
                    .filter(|n| n.is_ascii_alphanumeric() || **n == '_')
                {
                    name.push(n);
                    chars.next();
                }
                regex.push_str(if c == ':' { "([^/.?]+)" } else { "(.+?)" });
                names.push(name);
            }
            other => regex.push_str(&regex::escape(&other.to_string())),
        }
    }
    regex.push('$');
    (Regex::new(&regex).expect("valid route pattern"), names)
}

/// `Rails::HealthController`
mod health {
    use campfire_kit::format;

    use super::*;

    pub async fn show(c: &mut Ctx) -> Result {
        match c.respond_to(&[&format::HTML, &format::JSON])? {
            f if *f == format::JSON => {
                let timestamp =
                    jiff::Timestamp::from_second(c.now().as_second()).unwrap_or(c.now());
                c.json(
                    StatusCode::OK,
                    &serde_json::json!({ "status": "up", "timestamp": timestamp.to_string() }),
                )
            }
            _ => Ok(c.html(
                r#"<!DOCTYPE html><html><body style="background-color: green"></body></html>"#,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Vectors {
        routes: Vec<RailsRoute>,
        recognitions: Vec<Recognition>,
    }

    #[derive(serde::Deserialize)]
    struct RailsRoute {
        verb: String,
        path: String,
        endpoint: String,
        defaults: std::collections::BTreeMap<String, String>,
    }

    #[derive(serde::Deserialize)]
    struct Recognition {
        verb: String,
        path: String,
        endpoint: Option<String>,
        params: std::collections::BTreeMap<String, String>,
    }

    fn vectors() -> Vectors {
        let json = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../vectors/campfire_routes.json"
        ));
        serde_json::from_str(json).unwrap()
    }

    /// Controllers the reference route set names but doesn't define, so `recognize_path` raises
    /// and these vectors still have a null endpoint. `rooms/settings` is one of them: the
    /// recorded routes keep `missing_controller`, while the runtime handles the GET.
    const MISSING_CONTROLLERS: &[&str] = &["rooms/settings"];

    #[test]
    fn retained_routes_keep_their_order_and_defaults() {
        let rails: Vec<_> = vectors()
            .routes
            .into_iter()
            .filter(|record| {
                routes()
                    .iter()
                    .any(|route| route.endpoint == record.endpoint)
            })
            .collect();
        let ours = routes();
        for (i, (rails, ours)) in rails.iter().zip(ours).enumerate() {
            let defaults: std::collections::BTreeMap<String, String> = ours
                .defaults
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            assert_eq!(
                (
                    rails.verb.as_str(),
                    rails.path.as_str(),
                    rails.endpoint.as_str(),
                    &rails.defaults
                ),
                (ours.verb.as_str(), ours.pattern, ours.endpoint, &defaults),
                "route #{i}"
            );
        }
        assert_eq!(
            rails.len(),
            ours.len(),
            "every retained route matches the recorded table"
        );
    }

    #[test]
    fn recognizes_paths_like_rails() {
        for mut sample in vectors().recognitions {
            if sample
                .endpoint
                .as_ref()
                .is_some_and(|endpoint| !routes().iter().any(|route| route.endpoint == endpoint))
            {
                continue;
            }
            if matches!(sample.verb.as_str(), "GET" | "HEAD")
                && let Some(kind) = sample
                    .path
                    .strip_prefix("/rooms/")
                    .map(|kind| kind.split('.').next().unwrap())
                    .filter(|kind| {
                        matches!(
                            *kind,
                            "opens" | "closeds" | "directs" | "boards" | "voices" | "stages"
                        )
                    })
            {
                sample.endpoint = Some(format!("rooms/{kind}#index"));
                sample.params.remove("id");
            }
            let method = Method::from_bytes(sample.verb.as_bytes()).unwrap();
            let path = normalize_path(&sample.path);
            let recognized = recognize(&method, &path).unwrap();
            match (&sample.endpoint, recognized) {
                (Some(endpoint), Some((route, params))) => {
                    assert_eq!(route.endpoint, endpoint, "{} {}", sample.verb, sample.path);
                    let mut params: std::collections::BTreeMap<String, String> = params
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                        .collect();
                    params.remove("controller");
                    params.remove("action");
                    assert_eq!(params, sample.params, "{} {}", sample.verb, sample.path);
                }
                (None, Some((route, _))) => {
                    assert!(
                        MISSING_CONTROLLERS.contains(&route.controller()),
                        "{} {} matched {}",
                        sample.verb,
                        sample.path,
                        route.endpoint
                    )
                }
                (None, None) => {}
                (Some(endpoint), None) => {
                    panic!("{} {} should be {endpoint}", sample.verb, sample.path)
                }
            }
        }
    }

    #[test]
    fn superseded_writes_and_framework_stubs_are_not_routed() {
        for (method, path) in [
            (Method::POST, "/rooms/1/messages"),
            (Method::PATCH, "/rooms/1/messages/2.json"),
            (Method::POST, "/rooms/1/reads"),
            (Method::DELETE, "/rooms/1"),
            (
                Method::GET,
                "/rails/conductor/action_mailbox/inbound_emails",
            ),
            (Method::GET, "/cable"),
        ] {
            assert!(
                recognize(&method, path).unwrap().is_none(),
                "{method} {path}"
            );
        }
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("//rooms//1//"), "/rooms/1");
        assert_eq!(normalize_path("/a%2fb"), "/a%2Fb");
    }
}

#[cfg(test)]
mod agent_surface_tests;

#[cfg(test)]
mod agent_legacy_bot_tests;
#[cfg(test)]
mod bot_http_tests;
#[cfg(test)]
mod sticker_bot_tests;

#[cfg(test)]
mod agent_conversation_tests;
#[cfg(test)]
mod agent_read_scope_tests;

#[cfg(test)]
mod agent_fizzy_tests;

#[cfg(test)]
mod agent_fizzy_action_tests;

#[cfg(test)]
mod agent_reads_tests;

#[cfg(test)]
mod agent_pins_tests;

#[cfg(test)]
mod agent_permissions_tests;
#[cfg(test)]
mod agent_polls_tests;

#[cfg(test)]
mod agent_reactions_tests;

#[cfg(test)]
mod agent_polling_tests;

#[cfg(test)]
mod agent_next6_named_tests;
#[cfg(test)]
mod agent_work_named_tests;
#[cfg(test)]
mod agent_work_validation_tests;
#[cfg(test)]
mod agent_work_writes_tests;

#[cfg(test)]
mod agent_pr227_tests;
#[cfg(test)]
mod ws12_activity_helper_named_tests;
#[cfg(test)]
mod ws12_agent_work_query_tests;
#[cfg(test)]
mod ws12_huddle_copy_tests;
#[cfg(test)]
mod ws12_unread_broadcast_tests;

#[cfg(test)]
mod agent_attachments_tests;

#[cfg(test)]
mod agent_review_tests;

#[cfg(test)]
mod agent_review_r2_tests;
#[cfg(test)]
mod agent_review_r3_tests;
#[cfg(test)]
mod agent_review_r4_tests;
#[cfg(test)]
mod agent_review_r5_tests;

#[cfg(test)]
mod agent_array_read_tests;

#[cfg(test)]
mod agent_array_shape_tests;

#[cfg(test)]
mod agent_budget_notice_tests;

#[cfg(test)]
mod ws12_private_pr_owner_tests;

#[cfg(test)]
mod ws12_inbox_remaining_tests;

#[cfg(test)]
mod ws12_work_remaining_tests;

#[cfg(test)]
mod oauth_tests;

#[cfg(test)]
mod oauth_browser_tests;
