//! Three process-wide timers on the existing runtime, including when many
//! workspaces share a listener. Only weak registrations outlive the app.
use super::{PgStore, domains::sync_push::Sync, http};
use futures_util::{StreamExt, stream};
use std::{
    io,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::time::{MissedTickBehavior, interval, timeout};

pub(super) struct Registration {
    store: PgStore,
    sync: Arc<Sync>,
}

static ACTIVE: Mutex<Vec<Weak<Registration>>> = Mutex::new(Vec::new());
static FLUSH_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub(super) fn register(state: &http::AppState) -> io::Result<Arc<Registration>> {
    let entry = Arc::new(Registration {
        store: state
            .store()
            .map_err(|_| io::Error::other("workspace store unavailable"))?
            .clone(),
        sync: state
            .service::<Sync>()
            .map_err(|_| io::Error::other("workspace sync unavailable"))?,
    });
    ACTIVE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Arc::downgrade(&entry));
    Ok(entry)
}

fn active() -> Vec<Arc<Registration>> {
    let mut all = ACTIVE.lock().unwrap_or_else(|p| p.into_inner());
    all.retain(|entry| entry.strong_count() != 0);
    all.iter().filter_map(Weak::upgrade).collect()
}

impl Registration {
    async fn flush(&self) -> core_domain::Result<()> {
        let _permit = FLUSH_PERMITS
            .acquire()
            .await
            .map_err(|_| core_domain::CoreError::Busy)?;
        self.store.flush_boards().await
    }

    pub(super) async fn drain(&self) {
        // Best effort only. An expired generation must never reclaim the lease.
        let _ = timeout(Duration::from_secs(2), async {
            while self.store.has_dirty_boards() {
                self.flush().await?;
            }
            core_domain::Result::Ok(())
        })
        .await;
    }
}

async fn every<F, Fut>(period: Duration, tick: F)
where
    F: Fn(Vec<Arc<Registration>>) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut timer = interval(period);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        tick(active()).await;
    }
}

pub(super) async fn run() {
    // Dropping the set when the server returns cancels all timers. No tasks
    // are created on a board lookup, a mutation, or workspace activation.
    let mut jobs = tokio::task::JoinSet::new();
    jobs.spawn(every(Duration::from_secs(5), |entries| async move {
        stream::iter(entries.into_iter().filter(|e| e.store.has_dirty_boards()))
            .for_each_concurrent(2, |entry| async move {
                if entry.flush().await.is_err() {
                    eprintln!("WARN: board snapshot flush deferred");
                }
            })
            .await;
    }));
    jobs.spawn(every(Duration::from_millis(500), |entries| async move {
        for entry in entries {
            if let Some(wid) = entry.store.take_board_notice() {
                entry.sync.streams.notify_change(wid);
            }
        }
    }));
    jobs.spawn(every(Duration::from_secs(60), |entries| async move {
        for entry in entries {
            entry.store.maintain_boards();
            tokio::task::yield_now().await;
        }
    }));
    let _ = jobs.join_next().await;
}
