//! The durable list closes every gap in the in-memory watch, including
//! a process crash or cancellation between database COMMIT and notification.
use super::{CoreError, Duration, jobs};
use core_domain::Result;
use tokio::{
    sync::watch,
    time::{Instant, sleep, sleep_until, timeout},
};
use uuid::Uuid;

pub(super) const JOB: jobs::Job = jobs::Job {
    name: "sync.publish",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::LongLived(Duration::from_secs(1)),
    stop: jobs::Stop::Cancel,
    wake_topics: &[],
    run: |run| Box::pin(publish(run)),
};

const COALESCE: Duration = Duration::from_millis(25);
const RECOVERY: Duration = Duration::from_secs(15);
const MAX_RECOVERY: Duration = Duration::from_secs(90);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(2);

fn jitter(span: Duration) -> Duration {
    Duration::from_millis((Uuid::new_v4().as_u128() % span.as_millis()) as u64)
}

#[derive(Debug, PartialEq, Eq)]
enum Poll {
    Probe,
    Publish,
}

enum Batch {
    Empty,
    Drained,
    More,
}

struct Backoff {
    idle: Duration,
    retry: Duration,
    next_warn: Instant,
}

impl Backoff {
    fn new() -> Self {
        Self {
            idle: RECOVERY,
            retry: FIRST_RETRY,
            next_warn: Instant::now(),
        }
    }

    // The outer supervisor only sees the end of this long-lived job. Keep
    // transient failures local so successful batches break the retry streak.
    async fn next(
        &mut self,
        result: Result<Batch>,
        pending: &mut watch::Receiver<()>,
    ) -> Result<Poll> {
        match result {
            Err(error @ (CoreError::Busy | CoreError::Timeout)) => {
                self.idle = RECOVERY;
                let now = Instant::now();
                let delay = self.retry + jitter(self.retry);
                if now >= self.next_warn
                    && (self.retry > FIRST_RETRY || error == CoreError::Timeout)
                {
                    eprintln!("WARN: job sync.publish failed ({error:?}), retry in {delay:?}");
                    self.next_warn = now + Duration::from_secs(30);
                }
                self.retry = (self.retry * 2).min(MAX_RETRY / 2);
                // Even continuous notifications must leave a busy DB a breather.
                if let Ok(wake) = timeout(delay, pending.changed()).await {
                    wake.map_err(|_| CoreError::Busy)?;
                    sleep_until(now + FIRST_RETRY).await;
                    return Ok(Poll::Publish);
                }
                // A failed attempt may already have consumed the only hint.
                return Ok(Poll::Probe);
            }
            Err(error) => return Err(error),
            Ok(batch) => {
                self.retry = FIRST_RETRY;
                if !matches!(batch, Batch::Empty) {
                    self.idle = RECOVERY;
                }
                if matches!(batch, Batch::More) {
                    return Ok(Poll::Publish);
                }
            }
        }

        // Spread the polls even at the cap. Only consecutive empty timer
        // probes increase the delay. A notification restores the short poll.
        let span = (self.idle / 4).min(RECOVERY);
        let delay = self.idle.min(MAX_RECOVERY - span) + jitter(span);
        let poll = wait(pending, delay).await?;
        self.idle = match poll {
            Poll::Probe => (self.idle * 2).min(MAX_RECOVERY),
            Poll::Publish => RECOVERY,
        };
        Ok(poll)
    }
}

async fn wait(pending: &mut watch::Receiver<()>, delay: Duration) -> Result<Poll> {
    if let Ok(wake) = timeout(delay, pending.changed()).await {
        wake.map_err(|_| CoreError::Busy)?;
        // Fixed window from the first commit, never extended by later writes.
        sleep(COALESCE).await;
        return Ok(Poll::Publish);
    }
    Ok(Poll::Probe)
}

async fn publish(run: jobs::Run) -> Result<Option<Instant>> {
    let store = run.state.store()?;
    let mut pending = store.watch_sync_outbox();
    let limit = run.state.optional_service::<jobs::JobConcurrency>();
    let mut backoff = Backoff::new();
    // Subscribe before staggering startup. Always recover durable work even
    // if the previous publisher stopped before sending a notification.
    let mut poll = wait(&mut pending, jitter(Duration::from_millis(250))).await?;
    loop {
        let permit = if let Some(limit) = &limit {
            Some(
                limit
                    .semaphore()
                    .acquire()
                    .await
                    .map_err(|_| CoreError::Busy)?,
            )
        } else {
            None
        };
        // Consume hints only BEFORE the snapshot. Commits racing either the
        // read-only probe or the claim leave another wake pending.
        pending.borrow_and_update();
        let result = async {
            if poll == Poll::Probe && !store.has_pending_sync(&run.context).await? {
                return Ok(Batch::Empty);
            }
            if store.publish_sync(&run.context, &run.fence).await? {
                Ok(Batch::More)
            } else {
                Ok(Batch::Drained)
            }
        }
        .await;
        drop(permit);
        // The supervisor cancels this future on shutdown or lease loss.
        poll = backoff.next(result, &mut pending).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn success_resets_even_when_another_batch_is_due() {
        let (_tx, mut pending) = watch::channel(());
        let mut backoff = Backoff::new();
        for _ in 0..10 {
            let start = Instant::now();
            assert_eq!(
                backoff.next(Err(CoreError::Busy), &mut pending).await,
                Ok(Poll::Probe)
            );
            assert!((FIRST_RETRY..=FIRST_RETRY * 2).contains(&start.elapsed()));
            let start = Instant::now();
            assert_eq!(
                backoff.next(Ok(Batch::More), &mut pending).await,
                Ok(Poll::Publish)
            );
            assert_eq!(start.elapsed(), Duration::ZERO);
        }
        for error in [
            CoreError::StaleFence,
            CoreError::Forbidden,
            CoreError::Internal,
        ] {
            assert_eq!(
                backoff.next(Err(error.clone()), &mut pending).await,
                Err(error)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retries_are_bounded_and_a_racing_commit_can_wake_them() {
        let (tx, mut pending) = watch::channel(());
        let mut backoff = Backoff::new();
        for _ in 0..10 {
            let start = Instant::now();
            assert_eq!(
                backoff.next(Err(CoreError::Timeout), &mut pending).await,
                Ok(Poll::Probe)
            );
            assert!((FIRST_RETRY..=MAX_RETRY).contains(&start.elapsed()));
        }
        tx.send_replace(());
        let start = Instant::now();
        assert_eq!(
            backoff.next(Err(CoreError::Busy), &mut pending).await,
            Ok(Poll::Publish)
        );
        assert!((FIRST_RETRY..FIRST_RETRY * 2).contains(&start.elapsed()));
        assert_eq!(
            backoff.next(Ok(Batch::Drained), &mut pending).await,
            Ok(Poll::Probe)
        );
        assert_eq!(backoff.retry, FIRST_RETRY);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_recovery_spreads_and_resets_on_a_watch_notification() {
        let (tx, mut pending) = watch::channel(());
        let mut backoff = Backoff::new();
        for (floor, ceiling) in [(15, 19), (30, 38), (60, 75), (75, 90), (75, 90)] {
            let start = Instant::now();
            assert_eq!(
                backoff.next(Ok(Batch::Empty), &mut pending).await,
                Ok(Poll::Probe)
            );
            assert!(
                (Duration::from_secs(floor)..=Duration::from_secs(ceiling))
                    .contains(&start.elapsed())
            );
        }
        tx.send_replace(());
        let start = Instant::now();
        assert_eq!(
            backoff.next(Ok(Batch::Empty), &mut pending).await,
            Ok(Poll::Publish)
        );
        assert!((COALESCE..COALESCE * 2).contains(&start.elapsed()));
        assert_eq!(backoff.idle, RECOVERY);
    }
}
