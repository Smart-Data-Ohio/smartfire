use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

/// An in-process hint to recheck work in SQLite. Waiters also poll for
/// commits from other processes.
#[derive(Clone)]
pub struct WorkWakeHub {
    boards: Arc<Mutex<HashMap<i64, watch::Sender<u64>>>>,
    checks: Arc<Semaphore>,
}

impl Default for WorkWakeHub {
    fn default() -> Self {
        Self {
            boards: Arc::default(),
            checks: Arc::new(Semaphore::new(4)),
        }
    }
}

pub struct BoardWaiter {
    hub: WorkWakeHub,
    board: i64,
    receiver: Option<watch::Receiver<u64>>,
}

impl BoardWaiter {
    #[cfg(feature = "test-support")]
    pub fn has_changed(&self) -> bool {
        self.receiver
            .as_ref()
            .expect("live board waiter")
            .has_changed()
            .unwrap_or(false)
    }

    pub async fn changed(&mut self) {
        let _ = self
            .receiver
            .as_mut()
            .expect("live board waiter")
            .changed()
            .await;
    }
}

impl Drop for BoardWaiter {
    fn drop(&mut self) {
        let mut boards = self.hub.boards.lock().unwrap();
        self.receiver.take();
        if boards
            .get(&self.board)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            boards.remove(&self.board);
        }
    }
}

impl WorkWakeHub {
    pub fn subscribe(&self, board: i64) -> BoardWaiter {
        let receiver = self
            .boards
            .lock()
            .unwrap()
            .entry(board)
            .or_insert_with(|| watch::channel(0).0)
            .subscribe();
        BoardWaiter {
            hub: self.clone(),
            board,
            receiver: Some(receiver),
        }
    }

    pub async fn check_permit(&self) -> OwnedSemaphorePermit {
        self.checks
            .clone()
            .acquire_owned()
            .await
            .expect("work wake semaphore is never closed")
    }

    #[cfg(feature = "test-support")]
    pub fn waiter_count(&self) -> usize {
        self.boards
            .lock()
            .unwrap()
            .values()
            .map(watch::Sender::receiver_count)
            .sum()
    }

    pub fn wake(&self, board: i64) {
        if let Some(sender) = self.boards.lock().unwrap().get(&board) {
            sender.send_modify(|generation| *generation = generation.wrapping_add(1));
        }
    }
}
