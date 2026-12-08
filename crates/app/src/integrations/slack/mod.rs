//! Slack importer domain, matching `app/models/slack/*`. No HTML dependencies.
pub mod catalog;
pub mod client;
pub mod connections;
pub mod markdown;
pub mod oauth;
pub mod options;
pub mod payload;
pub mod rate_limit;

pub mod conversations;
pub mod jobs;
pub mod runner;
pub mod store;
pub mod undoer;
pub mod users;
pub mod writer;
