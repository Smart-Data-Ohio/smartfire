use tokio::sync::watch;

/// An in-process hint to recheck work in SQLite. Waiters also poll for
/// commits from other processes.
#[derive(Clone)]
pub struct WorkWakeHub {
    changed: watch::Sender<()>,
}

impl Default for WorkWakeHub {
    fn default() -> Self {
        Self {
            changed: watch::channel(()).0,
        }
    }
}

impl WorkWakeHub {
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    #[cfg(feature = "test-support")]
    pub fn waiter_count(&self) -> usize {
        self.changed.receiver_count()
    }

    pub fn wake(&self) {
        self.changed.send_replace(());
    }
}
