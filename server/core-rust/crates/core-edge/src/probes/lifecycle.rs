//! Stop admission under the same lock that publishes a new run. The write
//! barrier then accounts for every admitted operation, including legacy reads.
use super::*;
use futures_util::{StreamExt, stream};
use std::{future::IntoFuture, io};

const FINAL_DRAIN: Duration = Duration::from_secs(4);

impl<P: Ports> Channel<P> {
    pub(super) fn closing(&self) -> Result<bool> {
        match self.window() {
            WindowState::Open => Ok(self.registry.lock().map_err(|_| BUSY)?.closing),
            WindowState::Closing => Ok(true),
            WindowState::Closed => Err(DENIED),
        }
    }

    pub(super) fn run(
        &self,
        id: Uuid,
        step: &str,
        close: bool,
    ) -> Result<Option<Arc<AsyncMutex<Run>>>> {
        let until = self.until.ok_or(DENIED)?;
        let mut registry = self.registry.lock().map_err(|_| BUSY)?;
        let phase = self.window();
        require(phase != WindowState::Closed)?;
        if registry.closing || phase == WindowState::Closing {
            require(close)?;
            let entry = registry.runs.get(&id).cloned();
            require(entry.is_some() || registry.retired.get(&id).is_some_and(|s| s == step))?;
            return Ok(entry);
        }
        let runs = &mut registry.runs;
        if runs.len() >= 512 && !runs.contains_key(&id) {
            return Err(BUSY);
        }
        Ok(Some(
            runs.entry(id)
                .or_insert_with(|| Arc::new(AsyncMutex::new(Run::new(step, until))))
                .clone(),
        ))
    }

    pub(super) async fn remove(&self, id: Uuid, run: &mut Run) -> Result<()> {
        if !run.dirty {
            return Ok(());
        }
        if self.gate.is_some() {
            require(self.active())?;
        }
        let removal = run.removing.get_or_insert_with(|| {
            let ports = self.ports.clone();
            let owned = marker(self.cut.permit.cut_id, id);
            Box::pin(async move { ports.delete_and_count(&owned).await })
        });
        let remaining = removal.await;
        run.removing = None;
        require(remaining? == 0)?;
        run.dirty = false;
        Ok(())
    }

    pub(super) async fn close(&self, id: Uuid, run: &mut Run) -> Result<()> {
        run.closed = true;
        run.grant = None;
        self.remove(id, run).await
    }

    async fn retire(&self, id: Uuid, entry: Arc<AsyncMutex<Run>>, all: bool) -> Result<()> {
        let mut run = entry.lock().await;
        if all || run.expires <= Instant::now() {
            self.close(id, &mut run).await?;
            self.forget(id, &entry, &run.step)?;
        }
        Ok(())
    }

    pub(super) fn forget(&self, id: Uuid, entry: &Arc<AsyncMutex<Run>>, step: &str) -> Result<()> {
        // A previous pass might have retired this entry while we waited.
        // Never remove a subsequent run which happens to reuse the key.
        let mut registry = self.registry.lock().map_err(|_| BUSY)?;
        if registry
            .runs
            .get(&id)
            .is_some_and(|v| Arc::ptr_eq(v, entry))
        {
            registry.runs.remove(&id);
            // Bound the retry cache. An unknown ID cannot prove cleanup.
            if registry.retired.len() < 512 {
                registry.retired.insert(id, step.to_owned());
            }
        }
        Ok(())
    }

    pub async fn reap(&self, all: bool) -> Result<()> {
        let entries = self.registry.lock().map_err(|_| BUSY)?.runs.clone();
        // Keep below Live's queue bound. The signed W bridge is still the
        // single executor. A blocked run lock cannot stall all later entries.
        let mut work = stream::iter(entries)
            .map(|(id, entry)| self.retire(id, entry, all))
            .buffer_unordered(8);
        let mut result = Ok(());
        while let Some(status) = work.next().await {
            result = result.and(status);
        }
        result
    }

    /// Concurrent callers share a sweep owned by the listener. It survives
    /// the HTTP timeout and a dropped controller connection.
    pub(super) async fn drain(self: &Arc<Self>) -> Result<()> {
        let mut done = {
            let mut registry = self.registry.lock().map_err(|_| BUSY)?;
            registry.closing = true;
            let pending = registry.sweep.as_ref().filter(|rx| match *rx.borrow() {
                Some(result) => result.is_ok(),
                None => !rx.is_closed(),
            });
            if let Some(rx) = pending {
                rx.clone()
            } else {
                let (tx, rx) = watch::channel(None);
                registry.sweep = Some(rx.clone());
                let state = self.clone();
                tokio::spawn(async move {
                    let status = tokio::select! {
                        biased;
                        _ = state.listener_gone.cancelled() => Err(BUSY),
                        result = async {
                            let _drained = state.activity.write().await;
                            state.reap(true).await
                        } => result,
                    };
                    let _ = tx.send_replace(Some(status));
                });
                rx
            }
        };
        let status = *done.wait_for(Option::is_some).await.map_err(|_| BUSY)?;
        status.ok_or(BUSY)?
    }

    async fn monitor(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if !self.active() {
                break;
            }
            match timeout(Duration::from_secs(2), self.authorize()).await {
                Ok(Ok(())) => (),
                // A busy database does not authorize any request. Keep the
                // socket available for an authenticated retry within the cut.
                Ok(Err(BUSY)) | Err(_) if self.active() => continue,
                _ => break,
            }
            let _active = self.activity.read().await;
            if matches!(self.closing(), Ok(false)) {
                let _ = timeout(Duration::from_secs(2), self.reap(false)).await;
            }
        }
    }
}

/// Only socket::serve supplies a listener in production. Keep the guard and
/// the bridge until axum reports the final response and connections drained.
pub(super) async fn listen<P: Ports>(
    listener: impl axum::serve::Listener<Addr: std::fmt::Debug>,
    state: Arc<Channel<P>>,
) -> io::Result<()> {
    serve_router(listener, state.clone().router(), state).await
}

pub(super) async fn serve_router<P: Ports>(
    listener: impl axum::serve::Listener<Addr: std::fmt::Debug>,
    router: Router,
    state: Arc<Channel<P>>,
) -> io::Result<()> {
    let until = state.until.ok_or(io::ErrorKind::PermissionDenied)?;
    // Axum runs accepted connections in independent tasks. An outer G
    // cancellation must also stop admission on those keep-alive connections.
    let _stop_on_drop = state.stop.clone().drop_guard();
    let _abort = state.listener_gone.clone().drop_guard();
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(state.stop.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        biased;
        _ = state.stop.cancelled() => (),
        _ = state.cut.permit.revoked.cancelled() => (),
        _ = state.lease_revoked.cancelled() => (),
        _ = tokio::time::sleep_until(until) => (),
        _ = state.monitor() => (),
        result = &mut server => return result,
    }
    // Losing the window or either fence stops *all* writes. An unresolved
    // marker must remain an error even if the socket has already disappeared.
    // sleep_until can win without monitor polling the marker at all.
    // Freeze the final observation before draining connections, never wait
    // for a late Closed to repair an unacknowledged or expired shutdown.
    let confirmed = state.gate.as_ref().is_none_or(|gate| {
        gate.current() == WindowState::Closed
            && gate.confirmed_closed()
            && !state.cut.permit.revoked.is_cancelled()
            && !state.lease_revoked.is_cancelled()
    });
    state.stop.cancel();
    state.listener_gone.cancel();
    timeout(FINAL_DRAIN, async {
        server.await?;
        let _drained = state.activity.write().await;
        let (closing, acknowledged, entries) = {
            let registry = state
                .registry
                .lock()
                .map_err(|_| io::Error::other("probe state unavailable"))?;
            (
                registry.closing,
                registry.acknowledged,
                registry.runs.clone(),
            )
        };
        if ((closing || state.gate.is_some()) && !acknowledged) || !confirmed {
            return Err(io::Error::other("probe shutdown unconfirmed"));
        }
        for entry in entries.values() {
            if entry.lock().await.dirty {
                return Err(io::Error::other("probe cleanup unconfirmed"));
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)?
}
