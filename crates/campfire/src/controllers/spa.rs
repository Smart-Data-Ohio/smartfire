//! `controllers::spa` lives in the campfire_controllers crate (plans/crate-split-plan.md).
//! This module re-exports it under its old path and mounts the tests that still need the whole
//! app.

pub use campfire_controllers::controllers::spa::*;

#[cfg(test)]
#[path = "signed_out_contracts_tests.rs"]
pub(crate) mod signed_out_contracts_tests;

#[cfg(test)]
#[path = "credential_change_tests.rs"]
mod credential_change_tests;
#[cfg(test)]
#[path = "email_address_tests.rs"]
mod email_address_tests;
#[cfg(test)]
#[path = "join_limit_tests.rs"]
mod join_limit_tests;
#[cfg(test)]
#[path = "password_reset_tests.rs"]
mod password_reset_tests;

#[cfg(test)]
#[path = "sudo_contracts_tests.rs"]
mod sudo_contracts_tests;

#[cfg(test)]
#[path = "spa_retained_redirect_tests.rs"]
mod retained_redirect_tests;

#[cfg(test)]
#[path = "spa_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "url_contract_tests.rs"]
mod url_contract_tests;

#[cfg(test)]
#[path = "url_contract_fixtures.rs"]
mod url_contract_fixtures;

#[cfg(test)]
#[path = "spa_api_tests.rs"]
pub(crate) mod api_tests;

#[cfg(test)]
#[path = "spa_api_activity_tests.rs"]
mod api_activity_tests;
#[cfg(test)]
#[path = "spa_api_agents_tests.rs"]
mod api_agents_tests;
#[cfg(test)]
#[path = "spa_api_composer_tests.rs"]
mod api_composer_tests;
#[cfg(test)]
#[path = "spa_api_directory_tests.rs"]
mod api_directory_tests;
#[cfg(test)]
#[path = "spa_api_dm_threads_tests.rs"]
mod api_dm_threads_tests;
#[cfg(test)]
#[path = "spa_api_s2_tests.rs"]
mod api_s2_tests;
#[cfg(test)]
#[path = "spa_api_threads_tests.rs"]
mod api_threads_tests;
#[cfg(test)]
#[path = "spa_api_work_tests.rs"]
mod api_work_tests;
#[cfg(test)]
#[path = "spa_message_notified_tests.rs"]
mod message_notified_tests;
#[cfg(test)]
#[path = "spa_private_media_tests.rs"]
mod private_media_tests;
#[cfg(test)]
#[path = "spa_settings_tests.rs"]
mod settings_tests;
#[cfg(test)]
#[path = "spa_api_board_automations_tests.rs"]
mod spa_api_board_automations_tests;
#[cfg(test)]
#[path = "spa_api_board_tests.rs"]
mod spa_api_board_tests;
#[cfg(test)]
#[path = "spa_api_work_links_tests.rs"]
mod spa_api_work_links_tests;
#[cfg(test)]
#[path = "spa_unrenderable_message_tests.rs"]
mod unrenderable_message_tests;
#[cfg(test)]
#[path = "spa_upload_size_tests.rs"]
mod upload_size_tests;

#[cfg(test)]
#[path = "spa_push_enrollment_tests.rs"]
mod push_enrollment_tests;

#[cfg(test)]
#[path = "spa_api_cards_tests.rs"]
mod api_cards_tests;
#[cfg(test)]
#[path = "spa_api_limits_tests.rs"]
mod api_limits_tests;
#[cfg(test)]
#[path = "spa_api_list_pages_tests.rs"]
mod api_list_pages_tests;
#[cfg(test)]
#[path = "spa_api_organize_tests.rs"]
mod api_organize_tests;
#[cfg(test)]
#[path = "spa_api_search_tests.rs"]
mod api_search_tests;
#[cfg(test)]
#[path = "spa_coexistence_tests.rs"]
mod coexistence_tests;
#[cfg(test)]
#[path = "spa_huddle_tests.rs"]
mod huddle_tests;

#[cfg(test)]
#[path = "spa_admin_tests.rs"]
mod admin_tests;
#[cfg(test)]
#[path = "spa_bot_avatar_tests.rs"]
mod bot_avatar_tests;
#[cfg(test)]
#[path = "spa_bots_tests.rs"]
mod bots_tests;
#[cfg(test)]
#[path = "spa_profile_banner_tests.rs"]
mod profile_banner_tests;
#[cfg(test)]
#[path = "spa_slack_tests.rs"]
mod slack_tests;
#[cfg(test)]
#[path = "spa_workspace_branding_tests.rs"]
mod workspace_branding_tests;

#[cfg(test)]
#[path = "spa_animated_emoji_tests.rs"]
mod animated_emoji_tests;

#[cfg(test)]
#[path = "spa_integrations_tests.rs"]
mod integrations_tests;

#[cfg(test)]
#[path = "spa_account_tests.rs"]
mod account_tests;

#[cfg(test)]
#[path = "spa_people_tests.rs"]
mod people_tests;

#[cfg(test)]
#[path = "spa_ignore_tests.rs"]
mod ignore_tests;

#[cfg(test)]
#[path = "spa_api_room_management_tests.rs"]
mod api_room_management_tests;

#[cfg(test)]
#[path = "spa_api_room_integrations_tests.rs"]
mod api_room_integrations_tests;

#[cfg(test)]
#[path = "spa_api_room_join_tests.rs"]
mod api_room_join_tests;

#[cfg(test)]
#[path = "spa_api_room_browse_tests.rs"]
mod api_room_browse_tests;

#[cfg(test)]
#[path = "spa_api_events_tests.rs"]
mod spa_api_events_tests;

#[cfg(test)]
#[path = "spa_api_fizzy_tests.rs"]
mod api_fizzy_tests;

#[cfg(test)]
#[path = "spa_api_drive_tests.rs"]
mod api_drive_tests;

#[cfg(test)]
#[path = "spa_tour_tests.rs"]
mod tour_tests;

#[cfg(test)]
#[path = "spa_api_announcements_tests.rs"]
mod api_announcements_tests;

#[cfg(test)]
#[path = "spa_welcome_tests.rs"]
mod welcome_tests;

#[cfg(test)]
#[path = "spa_api_soundboard_tests.rs"]
mod api_soundboard_tests;

#[cfg(test)]
#[path = "spa_api_notification_sound_tests.rs"]
mod api_notification_sound_tests;

#[cfg(test)]
#[path = "spa_api_sticker_tests.rs"]
mod api_sticker_tests;

#[cfg(test)]
#[path = "spa_api_gif_tests.rs"]
mod api_gif_tests;

#[cfg(test)]
#[path = "spa_template_tests.rs"]
mod template_tests;

#[cfg(test)]
#[path = "spa_me_agents_tests.rs"]
mod me_agents_tests;
