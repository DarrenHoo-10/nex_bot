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
    supervise_with(state, crate::domains::JOB_REGISTRY, server).await
}

/// The caller binds all listeners before entering. Reject invalid job
/// registrations before activation can commit a lease or recover effects.
pub async fn supervise_with(
    state: &AppState,
    registry: &'static [&'static [super::jobs::Job]],
    server: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    supervise_checked(state, registry, async { Ok(()) }, server).await
}

/// Fenced site reads must follow activation and precede the first job poll.
pub async fn supervise_checked(
    state: &AppState,
    registry: &'static [&'static [super::jobs::Job]],
    ready: impl Future<Output = io::Result<()>>,
    server: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let server = super::jobs::run_registered(state, registry, server)?;
    if state.shutdown.is_cancelled() {
        return Err(io::Error::other("startup cancelled"));
    }
    let (Ok(store), Ok(config)) = (state.store(), state.config()) else {
        ready.await?;
        return server.await;
    };
    let now = config.now;
    let start = now();
    if let Err(error) = store.activate().await {
        store.revoke();
        state.shutdown.cancel();
        eprintln!(
            "ERROR: workspace lease activation failed ({})",
            super::jobs::category(&error)
        );
        return Err(io::Error::other("workspace lease unavailable"));
    }
    // Listeners are bound, the whole registry was validated, and this
    // generation owns the writer. No jobs or request handlers run yet.
    if let Some(log) = state.protection_log()
        && (log.activate(store).await.is_err() || store.renew_current().await.is_err())
    {
        store.revoke();
        state.shutdown.cancel();
        return Err(io::Error::other("protection log unavailable"));
    }
    if let Err(e) = ready.await {
        store.revoke();
        state.shutdown.cancel();
        return Err(e);
    }
    let revoked = store.revoked();
    tokio::pin!(server);
    let lease = monitor(start, now, || store.renew_current());
    if let Some(result) = while_held(server.as_mut(), revoked.cancelled(), lease).await {
        return result;
    }
    store.revoke();
    state.shutdown.cancel();
    server.await?;
    Err(io::Error::other("workspace lease lost"))
}

/// Keeps the lease until the server has finished, draining included: the last
/// receipts still need it, and calls to the outside must stop once another
/// process may own the workspace. `None` if the lease is lost before that.
async fn while_held<T>(
    server: impl Future<Output = T>,
    revoked: impl Future<Output = ()>,
    lease: impl Future<Output = ()>,
) -> Option<T> {
    tokio::select! {
        biased;
        ()=revoked=>None,
        result=server=>Some(result),
        ()=lease=>None,
    }
}

async fn monitor<F: Future<Output = core_domain::Result<()>>>(
    mut last: SystemTime,
    now: impl Fn() -> SystemTime,
    mut renew: impl FnMut() -> F,
) {
    const LEASE: Duration = Duration::from_secs(15);
    let mut monotonic = Instant::now();
    loop {
        // macOS monotonic timers pause during sleep. Check wall time often,
        // including immediately after a delayed database response.
        sleep(Duration::from_millis(200)).await;
        let at = now();
        let Ok(wall) = at.duration_since(last) else {
            return;
        };
        let elapsed = wall.max(monotonic.elapsed());
        if elapsed >= LEASE {
            return;
        }
        if elapsed < Duration::from_secs(5) {
            continue;
        }
        let attempt = Instant::now();
        let budget = Duration::from_secs(2).min(LEASE - elapsed);
        let result = timeout(budget, renew()).await;
        let after = now();
        if after < at
            || monotonic.elapsed() >= LEASE
            || !after.duration_since(last).is_ok_and(|d| d < LEASE)
        {
            return;
        }
        match result {
            Ok(Ok(())) => {
                last = at;
                monotonic = attempt;
            }
            Ok(Err(CoreError::StaleFence | CoreError::Forbidden)) => return,
            // A timeout does not prove a lost lease. Never move the start on error.
            Ok(Err(_)) | Err(_) => continue,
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
    async fn lease_is_renewed_and_watched_until_the_drain_ends() {
        let renewals = Cell::new(0);
        // Runs for a second, then drains for as long as a job may.
        let server = || sleep(Duration::from_secs(1) + super::super::DRAIN_TIMEOUT);
        for (valid, finished) in [(usize::MAX, Some(())), (1, None)] {
            renewals.set(0);
            let start = Instant::now();
            let lease = monitor(
                SystemTime::UNIX_EPOCH,
                || SystemTime::UNIX_EPOCH + start.elapsed(),
                || async {
                    renewals.set(renewals.get() + 1);
                    if renewals.get() > valid {
                        return Err(CoreError::StaleFence);
                    }
                    Ok(())
                },
            );
            let result = while_held(server(), std::future::pending(), lease).await;
            assert_eq!(result, finished);
            assert!(renewals.get() >= 2);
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
    #[tokio::test(start_paused = true)]
    async fn transient_renewal_timeout_and_pool_pressure_recover_before_expiry() {
        let attempts = Cell::new(0);
        let start = Instant::now();
        monitor(
            SystemTime::UNIX_EPOCH,
            || SystemTime::UNIX_EPOCH,
            || async {
                attempts.set(attempts.get() + 1);
                match attempts.get() {
                    1 => std::future::pending().await,
                    2 => Err(CoreError::Busy),
                    3 => Err(CoreError::Timeout),
                    4 => Ok(()),
                    _ => Err(CoreError::Forbidden),
                }
            },
        )
        .await;
        assert_eq!(attempts.get(), 5);
        assert!(start.elapsed() >= Duration::from_secs(12));
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_success_cannot_revive_an_expired_monotonic_window() {
        let attempts = Cell::new(0);
        monitor(
            SystemTime::UNIX_EPOCH,
            || SystemTime::UNIX_EPOCH,
            || async {
                attempts.set(attempts.get() + 1);
                if attempts.get() > 1 {
                    return Err(CoreError::StaleFence);
                }
                tokio::time::advance(Duration::from_secs(11)).await;
                Ok(())
            },
        )
        .await;
        assert_eq!(attempts.get(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_timeouts_are_capped_at_original_deadline() {
        let start = Instant::now();
        monitor(
            SystemTime::UNIX_EPOCH,
            || SystemTime::UNIX_EPOCH,
            std::future::pending,
        )
        .await;
        assert_eq!(start.elapsed(), Duration::from_secs(15));
    }
}
