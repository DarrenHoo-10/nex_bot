use super::{AppState, CoreError};
use std::{
    io,
    time::{Duration, SystemTime},
};
use tokio::time::{Instant, sleep, timeout};

/// The controller supplies a new Permit on the next process start. Never
/// replace the boot or revive a cancelled generation inside this process.
pub async fn supervise(
    state: &AppState,
    server: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let server = super::jobs::run_registered(state, crate::domains::JOB_REGISTRY, server);
    let (Ok(store), Ok(config)) = (state.store(), state.config()) else {
        return server.await;
    };
    let now = config.now;
    let start = now();
    if store.activate().await.is_err() {
        store.revoke();
        state.shutdown.cancel();
        return Err(io::Error::other("workspace lease unavailable"));
    }
    let revoked = store.revoked();
    tokio::pin!(server);
    tokio::select! {
        biased;
        ()=revoked.cancelled()=>{},
        result=&mut server=>return result,
        ()=state.shutdown.cancelled()=>return server.await,
        ()=monitor(start,now,||store.renew_current())=>{},
    }
    store.revoke();
    state.shutdown.cancel();
    server.await?;
    Err(io::Error::other("workspace lease lost"))
}

async fn monitor<F: Future<Output = core_domain::Result<()>>>(
    mut last: SystemTime,
    now: impl Fn() -> SystemTime,
    mut renew: impl FnMut() -> F,
) {
    let mut monotonic = Instant::now();
    loop {
        // macOS monotonic timers pause during sleep. Check wall time often,
        // including immediately after a delayed database response.
        sleep(Duration::from_millis(200)).await;
        let at = now();
        let Ok(wall) = at.duration_since(last) else {
            return;
        };
        let elapsed = monotonic.elapsed();
        if wall.max(elapsed) >= Duration::from_secs(15) {
            return;
        }
        if wall.max(elapsed) < Duration::from_secs(5) {
            continue;
        }
        let attempt = Instant::now();
        let result = timeout(Duration::from_secs(2), renew()).await;
        if !now()
            .duration_since(last)
            .is_ok_and(|d| d < Duration::from_secs(15))
        {
            return;
        }
        match result {
            Ok(Ok(())) => {
                last = at;
                monotonic = attempt;
            }
            Ok(Err(CoreError::Busy)) => continue,
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[tokio::test(start_paused = true)]
    async fn sleep_and_backward_wall_jump_stop_before_renewal() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        for jump in [
            base + Duration::from_secs(16),
            base - Duration::from_secs(1),
        ] {
            let start = Instant::now();
            monitor(
                base,
                || jump,
                || async { panic!("expired boot cannot renew") },
            )
            .await;
            assert!(start.elapsed() < Duration::from_secs(1));
        }
    }
    #[tokio::test(start_paused = true)]
    async fn busy_retries_stale_ends_monitor() {
        let attempts = Cell::new(0);
        monitor(
            SystemTime::UNIX_EPOCH,
            || SystemTime::UNIX_EPOCH,
            || async {
                attempts.set(attempts.get() + 1);
                match attempts.get() {
                    1 => Err(CoreError::Busy),
                    2 => Ok(()),
                    _ => Err(CoreError::StaleFence),
                }
            },
        )
        .await;
        assert_eq!(attempts.get(), 3);
    }
}
