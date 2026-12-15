//! `controllers::users` lives in the campfire_people crate (plans/crate-split-plan.md). This
//! module re-exports it under its old path and mounts the tests that still need the whole app.

pub use campfire_people::controllers::users::*;

#[cfg(test)]
mod preferences_tests;

#[cfg(test)]
mod joining_tests;

#[cfg(test)]
mod workspace_invite_tests;

#[cfg(test)]
mod join_contract_tests;

#[cfg(test)]
pub(crate) mod avatars {
    pub(crate) use campfire_people::controllers::users::avatars::*;

    #[path = "../avatar_image_tests.rs"]
    mod avatar_image_tests;
    mod original_tests;
    mod tests;
}

#[cfg(test)]
pub(crate) mod presences {
    pub(crate) use campfire_people::controllers::users::presences::*;

    mod tests;
}

#[cfg(test)]
pub(crate) mod statuses {

    mod tests;
}
