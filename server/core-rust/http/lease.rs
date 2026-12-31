use super::{AppState, CoreError};
use core_store::postgres::ActivationError;
use std::{
    io,
    time::{Duration, SystemTime},
};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

/// Covers a full 15s fencing lease TTL plus margin so a clean restart or crash
/// takeover waits out an expiring predecessor instead of failing immediately.
const CLAIM_RETRY_BUDGET: Duration = Duration::from_secs(20);
const CLAIM_INITIAL_BACKOFF: Duration = Duration::from_millis(250);
const CLAIM_MAX_BACKOFF: Duration = Duration::from_secs(1);
/// Keeps worst-case 16s job drain + lease release safely inside multi-workspace
/// STOP_LIMIT (18s) and supervisor stop timeout (20s).
const RELEASE_TIMEOUT: Duration = Duration::from_millis(1500);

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
    let revoked = store.revoked();
    let start = match activate_with_backoff(
        &state.shutdown,
        &revoked,
        CLAIM_RETRY_BUDGET,
        CLAIM_INITIAL_BACKOFF,
        CLAIM_MAX_BACKOFF,
        now,
        || store.try_activate(),
    )
    .await
    {
        Ok(start) => start,
        Err(error) => {
            store.revoke();
            if state.shutdown.is_cancelled() {
                return Err(io::Error::other("startup cancelled"));
            }
            state.shutdown.cancel();
            eprintln!(
                "ERROR: workspace lease activation failed ({})",
                activation_label(&error)
            );
            let kind = if error.retryable() {
                io::ErrorKind::TimedOut
            } else {
                io::ErrorKind::Other
            };
            return Err(io::Error::new(kind, "workspace lease unavailable"));
        }
    };
    // Listeners are bound, the whole registry was validated, and this
    // generation owns the writer. No jobs or request handlers run yet.
    if let Some(log) = state.protection_log()
        && (log.activate(store).await.is_err() || store.renew_current().await.is_err())
    {
        state.shutdown.cancel();
        release_best_effort(store).await;
        return Err(io::Error::other("protection log unavailable"));
    }
    if let Err(e) = ready.await {
        state.shutdown.cancel();
        release_best_effort(store).await;
        return Err(e);
    }
    tokio::pin!(server);
    let lease = monitor(start, now, || store.renew_current());
    if let Some(result) = while_held(server.as_mut(), revoked.cancelled(), lease).await {
        release_best_effort(store).await;
        return result;
    }
    store.revoke();
    state.shutdown.cancel();
    let drained = server.await;
    release_best_effort(store).await;
    drained?;
    Err(io::Error::other("workspace lease lost"))
}

fn activation_label(error: &ActivationError) -> &'static str {
    match error {
        ActivationError::Occupied => "P7001 occupied",
        ActivationError::Transient(err) | ActivationError::Fatal(err) => super::jobs::category(err),
    }
}

async fn activate_with_backoff<F, Fut>(
    shutdown: &CancellationToken,
    revoked: &CancellationToken,
    budget: Duration,
    initial_backoff: Duration,
    max_backoff: Duration,
    now: impl Fn() -> SystemTime,
    mut attempt: F,
) -> std::result::Result<SystemTime, ActivationError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<(), ActivationError>>,
{
    let deadline = Instant::now() + budget;
    let mut delay = initial_backoff;
    let mut attempts = 0usize;
    loop {
        if shutdown.is_cancelled() || revoked.is_cancelled() {
            return Err(ActivationError::Fatal(CoreError::StaleFence));
        }
        attempts += 1;
        let attempt_start = now();
        match attempt().await {
            Ok(()) => {
                if attempts > 1 {
                    eprintln!("INFO: workspace lease activated after {attempts} attempts");
                }
                return Ok(attempt_start);
            }
            Err(error) if !error.retryable() => return Err(error),
            Err(error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                if attempts == 1 {
                    eprintln!(
                        "WARN: workspace lease busy on startup ({}), retrying up to {}s",
                        activation_label(&error),
                        budget.as_secs()
                    );
                }
                let wait = delay.min(remaining);
                delay = delay.saturating_mul(2).min(max_backoff);
                tokio::select! {
                    biased;
                    () = shutdown.cancelled() => return Err(error),
                    () = revoked.cancelled() => {
                        return Err(ActivationError::Fatal(CoreError::StaleFence));
                    }
                    () = sleep(wait) => {}
                }
            }
        }
    }
}

async fn release_best_effort(store: &core_store::postgres::PgStore) {
    store.revoke();
    match timeout(RELEASE_TIMEOUT, store.release()).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            eprintln!(
                "WARN: workspace lease release failed ({})",
                super::jobs::category(&error)
            );
        }
        Err(_) => {
            eprintln!(
                "WARN: workspace lease release timed out after {}ms",
                RELEASE_TIMEOUT.as_millis()
            );
        }
    }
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

    #[tokio::test(start_paused = true)]
    async fn activate_with_backoff_retries_occupied_and_busy_then_returns_winning_timestamp() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(500);
        let origin = Instant::now();
        let attempts = Cell::new(0usize);
        let shutdown = CancellationToken::new();
        let revoked = CancellationToken::new();
        let start = activate_with_backoff(
            &shutdown,
            &revoked,
            Duration::from_secs(5),
            Duration::from_millis(250),
            Duration::from_secs(1),
            || base + origin.elapsed(),
            || async {
                attempts.set(attempts.get() + 1);
                match attempts.get() {
                    1 => Err(ActivationError::Occupied),
                    2 => Err(ActivationError::Transient(CoreError::Busy)),
                    _ => Ok(()),
                }
            },
        )
        .await
        .expect("activates after transient occupied and busy");
        assert_eq!(attempts.get(), 3);
        assert_eq!(origin.elapsed(), Duration::from_millis(750));
        assert_eq!(start, base + Duration::from_millis(750));
    }

    #[tokio::test(start_paused = true)]
    async fn activate_with_backoff_fails_immediately_on_fatal_error() {
        let origin = Instant::now();
        let attempts = Cell::new(0usize);
        let shutdown = CancellationToken::new();
        let revoked = CancellationToken::new();
        let err = activate_with_backoff(
            &shutdown,
            &revoked,
            Duration::from_secs(20),
            Duration::from_millis(250),
            Duration::from_secs(1),
            || SystemTime::UNIX_EPOCH,
            || async {
                attempts.set(attempts.get() + 1);
                Err(ActivationError::Fatal(CoreError::StaleFence))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, ActivationError::Fatal(CoreError::StaleFence));
        assert_eq!(attempts.get(), 1);
        assert_eq!(origin.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn activate_with_backoff_stops_at_budget_and_on_shutdown() {
        let origin = Instant::now();
        let attempts = Cell::new(0usize);
        let shutdown = CancellationToken::new();
        let revoked = CancellationToken::new();
        let err = activate_with_backoff(
            &shutdown,
            &revoked,
            Duration::from_secs(2),
            Duration::from_millis(250),
            Duration::from_secs(1),
            || SystemTime::UNIX_EPOCH,
            || async {
                attempts.set(attempts.get() + 1);
                Err(ActivationError::Occupied)
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err, ActivationError::Occupied);
        assert_eq!(origin.elapsed(), Duration::from_secs(2));
        assert!(attempts.get() >= 4);

        let shutdown_abort = CancellationToken::new();
        let trigger = shutdown_abort.clone();
        tokio::spawn(async move {
            sleep(Duration::from_millis(100)).await;
            trigger.cancel();
        });
        let abort_start = Instant::now();
        let err = activate_with_backoff(
            &shutdown_abort,
            &revoked,
            Duration::from_secs(20),
            Duration::from_secs(5),
            Duration::from_secs(5),
            || SystemTime::UNIX_EPOCH,
            || async { Err(ActivationError::Occupied) },
        )
        .await
        .unwrap_err();
        assert_eq!(err, ActivationError::Occupied);
        assert_eq!(abort_start.elapsed(), Duration::from_millis(100));
    }
}
