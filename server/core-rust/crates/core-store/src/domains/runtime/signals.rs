//! A stream may be ahead of PostgreSQL. A post-commit hint alone leaves a
//! window in which an old delta could be published after a stop or rotation.
//! Fence just the synchronous enqueue while an invalidating COMMIT is in
//! flight. No guard is held over I/O, and rollback also wakes the readers.
use super::*;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::sync::watch;

#[derive(Clone, Copy, Default)]
struct State {
    pending: usize,
    revision: u64,
}

type Channel = watch::Sender<State>;

fn channel(wid: Uuid) -> Arc<Channel> {
    static CHANNELS: LazyLock<Mutex<HashMap<Uuid, Weak<Channel>>>> = LazyLock::new(Mutex::default);
    let mut entries = CHANNELS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(active) = entries.get(&wid).and_then(Weak::upgrade) {
        return active;
    }
    entries.retain(|_, v| v.strong_count() > 0);
    let active = Arc::new(watch::channel(State::default()).0);
    entries.insert(wid, Arc::downgrade(&active));
    active
}

struct Invalidation(Arc<Channel>);

impl Drop for Invalidation {
    fn drop(&mut self) {
        self.0.send_modify(|state| {
            state.pending -= 1;
            state.revision = state.revision.wrapping_add(1);
        });
    }
}

impl PgWrite {
    /// Call in the same transaction as stop, forget, or vault mutation.
    /// The commit check owns the marker until the transaction is dropped.
    pub fn invalidate_runtime(&mut self) {
        let sender = channel(self.context().wid());
        let marker = std::sync::OnceLock::new();
        self.check_before_commit(Arc::new(move || {
            marker.get_or_init(|| {
                sender.send_modify(|state| state.pending += 1);
                Invalidation(sender.clone())
            });
            Ok(())
        }));
    }
}

#[derive(Clone)]
pub struct RuntimeWatch {
    sender: Arc<Channel>,
    changes: watch::Receiver<State>,
}

impl RuntimeWatch {
    pub fn new(wid: Uuid) -> Self {
        let sender = channel(wid);
        let changes = sender.subscribe();
        Self { sender, changes }
    }

    pub async fn changed(&mut self) {
        let _ = self.changes.changed().await;
    }

    /// Take this stamp BEFORE opening the repeatable-read snapshot.
    pub async fn snapshot(&mut self) -> u64 {
        loop {
            let state = *self.changes.borrow_and_update();
            if state.pending == 0 {
                return state.revision;
            }
            self.changed().await;
        }
    }

    /// Do not acknowledge an invalidation until a new snapshot was read.
    pub fn if_current<T>(&self, stamp: u64, f: impl FnOnce() -> T) -> Option<T> {
        let state = self.sender.borrow();
        (state.pending == 0 && state.revision == stamp).then(f)
    }
}
