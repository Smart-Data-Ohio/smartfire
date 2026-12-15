//! Sync authentication, revocation and after-commit event delivery.
pub mod board_digests;
mod connection;
mod event_cards;
mod github_cards;
mod github_notifier;
pub mod huddle_effects;
pub mod revocation;
pub mod sink;

use campfire_cable::{Config, Server};
use campfire_db::Database;

pub use crate::cable::{Broadcasts, Cable, broadcasts, user_gid};
pub use connection::SessionAuthenticator;

/// What the cable server needs from the app.
#[derive(Clone)]
pub struct Deps {
    pub db: Database,
    pub crypto: campfire_kit::SharedCrypto,
    pub clock: campfire_kit::SharedClock,
    /// `config.x.admin_session_idle_timeout`
    pub admin_session_idle_timeout: jiff::SignedDuration,
}

pub fn server(deps: Deps, config: Config) -> Cable {
    let authenticator = SessionAuthenticator::new(
        deps.db.clone(),
        deps.crypto.clone(),
        deps.clock.clone(),
        deps.admin_session_idle_timeout,
    );
    Server::new(config, authenticator)
}
