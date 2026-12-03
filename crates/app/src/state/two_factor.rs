//! WS14's live OAuth adapter plugs into this self-service seam separately from sudo.
use campfire_kit::{Ctx, Response, Result};
use std::sync::{Arc, RwLock};
/// Starts a single-use, browser-bound Google flow for this user's 2FA reauthentication.
/// The callback verifies the flow and freshly issued ID token before passing its subject
/// to `controllers::two_factor::finish_google_reauthentication`.
pub trait GoogleReauthentication: Send + Sync {
    fn configured(&self) -> bool;
    fn start(&self, c: &mut Ctx, user_id: i64) -> Result<Response>;
}
#[derive(Default)]
pub struct State {
    google: RwLock<Option<Arc<dyn GoogleReauthentication>>>,
}
impl State {
    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture_snapshot(&self) -> Self {
        Self {
            google: RwLock::new(
                self.google
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            ),
        }
    }

    #[allow(dead_code)] // WS14 installs its adapter at boot.
    pub fn install_google(&self, adapter: Arc<dyn GoogleReauthentication>) {
        *self.google.write().unwrap_or_else(|e| e.into_inner()) = Some(adapter);
    }
    pub fn google(&self) -> Option<Arc<dyn GoogleReauthentication>> {
        self.google
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|a| a.configured())
    }
}
