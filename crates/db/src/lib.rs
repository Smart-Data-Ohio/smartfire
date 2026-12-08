//! Campfire's data layer: rusqlite over the Rails schema, with models that write rows
//! exactly as Active Record does and perform the same callback side effects in the same
//! transactions. See `plans/rust-conversion.md`, "Persisted data".
//!
//! Reads take a `&Connection` (a reader, or the writer inside a write). Writes take a
//! [`Tx`], which carries the clock, the [`EventSink`] for side effects that leave the
//! database, and the after-commit queue.

pub mod additive;
pub mod broadcasts;
pub mod callbacks;
pub mod database;
pub mod error;
pub mod events;
#[cfg(feature = "test-support")]
pub mod fixtures;
pub mod migrations;
pub mod models;
pub mod rich_text;
pub mod room_counts;
pub mod schema;
pub mod time;

mod sql;

pub use sql::CachedStatements;

pub use database::{Config, Database, Env, Snapshot, Tx, run_write, run_write_durable};
pub use error::{Error, Errors, Result};
pub use events::{
    Broadcast, BroadcastRequest, Event, EventSink, Job, JobRequest, NullSink, RecordingSink,
};
pub use models::*;
pub use rich_text::{BasicRichText, RichText};
pub use room_counts::RoomCounts;
pub use rusqlite::Connection;
pub use time::{Clock, SystemClock, TestClock, Timestamp};

#[cfg(test)]
mod tests;

pub mod slash_commands;

// WS8bm2 picker metadata read seam.
pub mod command_suggestions;

pub mod autocomplete_users;

#[cfg(feature = "test-support")]
pub use database::FixtureAuthInputs;
