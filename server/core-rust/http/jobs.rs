//! One registration per owner and workspace. Work is sequential per job.
//! A new boot recovers durable intents before it processes timers.
use super::AppState;
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
    ports::Call,
};
use futures_util::future::BoxFuture;
use std::time::Duration;
use tokio::{
    task::JoinSet,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Owner {
    Edge,
    Workspace,
}
pub enum Schedule {
    Every(Duration),
    Due,
}
pub enum Stop {
    Cancel,
    Drain(Duration),
}
pub enum Phase {
    Recover,
    Tick,
}
pub struct Run {
    pub state: AppState,
    pub context: WorkspaceContext,
    pub fence: WriteFence,
    pub stop: CancellationToken,
    pub phase: Phase,
}
pub struct Job {
    pub name: &'static str,
    pub owner: Owner,
    pub schedule: Schedule,
    pub stop: Stop,
    /// Recover reconciles in-flight operations. Due jobs return the next
    /// wake-up time on each tick, including when their durable queue is empty.
    pub run: fn(Run) -> BoxFuture<'static, Result<Option<Instant>>>,
}

/// Keep the JoinSet in the controller and join it on shutdown. A job cannot
/// outlive a dropped registry. The trusted controller supplies a job grant.
pub fn start(
    state: &AppState,
    context: &WorkspaceContext,
    jobs: &'static [Job],
) -> Result<JoinSet<Result<()>>> {
    let jobs = validate(jobs.iter())?;
    Ok(start_jobs(state, context, jobs))
}

fn validate(jobs: impl Iterator<Item = &'static Job>) -> Result<Vec<&'static Job>> {
    // Reject the complete registry before any recovery callback can run.
    let jobs: Vec<_> = jobs.collect();
    let mut names = std::collections::BTreeSet::new();
    for job in &jobs {
        if job.owner != crate::OWNER
            || job.name.is_empty()
            || !names.insert(job.name)
            || matches!(job.schedule,Schedule::Every(d) if d.is_zero())
        {
            return Err(CoreError::Invalid);
        }
    }
    Ok(jobs)
}

fn start_jobs(
    state: &AppState,
    context: &WorkspaceContext,
    jobs: Vec<&'static Job>,
) -> JoinSet<Result<()>> {
    let mut set = JoinSet::new();
    for job in jobs {
        set.spawn(supervise(state.clone(), context.clone(), job));
    }
    set
}
/// Only the composition root supplies this verified local job identity.
/// It must never be taken from a current HTTP request.
pub struct Authorization(pub WorkspaceContext);

/// Validate synchronously before acquiring the lease. Spawning workers
/// and polling the already bound server wait for the returned future.
pub(crate) fn run_registered(
    state: &AppState,
    registry: &'static [&'static [Job]],
    server: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<impl Future<Output = std::io::Result<()>>> {
    use std::io;
    let jobs = validate(registry.iter().flat_map(|group| group.iter()))
        .map_err(|_| io::Error::other("invalid job registration"))?;
    let prepared = if jobs.is_empty() {
        None
    } else {
        let auth = state
            .service::<Authorization>()
            .map_err(|_| io::Error::other("missing job authorization"))?;
        if !matches!(auth.0.principal(), core_domain::access::Principal::Job(_)) {
            return Err(io::Error::other("invalid job principal"));
        }
        let store = state
            .store()
            .map_err(|_| io::Error::other("missing job store"))?;
        Some((auth, store.revoked()))
    };
    Ok(async move {
        let Some((auth, revoked)) = prepared else {
            return server.await;
        };
        let set = start_jobs(state, &auth.0, jobs);
        serve_with_jobs(&state.shutdown, revoked, set, server).await
    })
}

async fn serve_with_jobs(
    shutdown: &CancellationToken,
    revoked: CancellationToken,
    mut set: JoinSet<Result<()>>,
    server: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<()> {
    use std::io;
    tokio::pin!(server);
    let completed = tokio::select! {
        done=&mut server=>Some(done),
        ()=shutdown.cancelled()=>None,
        ()=revoked.cancelled()=>None,
    };
    shutdown.cancel();
    // HTTP and all workers drain concurrently. Keep joining after individual
    // errors so that other workers can persist their last receipts.
    let http = async {
        match completed {
            Some(result) => result,
            None => server.await,
        }
    };
    let drain = async {
        let mut failures = 0;
        let joins = async {
            while let Some(job) = set.join_next().await {
                if !matches!(job, Ok(Ok(()))) {
                    failures += 1;
                }
            }
        };
        // A job may drain for DRAIN_TIMEOUT itself. Leave it time to report.
        let limit = super::DRAIN_TIMEOUT + Duration::from_secs(1);
        if timeout(limit, joins).await.is_err() {
            eprintln!("WARN: job drain timed out, {} remaining", set.len());
            failures += set.len();
            set.abort_all();
        }
        failures
    };
    let (result, failures) = tokio::join!(http, drain);
    result?;
    if revoked.is_cancelled() {
        return Err(io::Error::other("workspace lease lost"));
    }
    if failures != 0 {
        return Err(io::Error::other(format!(
            "{failures} background jobs failed during drain"
        )));
    }
    Ok(())
}

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(30);
const LOG_INTERVAL: Duration = Duration::from_secs(30);
/// New work ends a long backoff early, but never adds to a busy database.
const WAKE_RETRY: Duration = Duration::from_secs(2);

struct Retry {
    delay: Duration,
    next_log: Instant,
    next_panic: Instant,
}
impl Retry {
    fn new() -> Self {
        Self {
            delay: FIRST_RETRY,
            next_log: Instant::now(),
            next_panic: Instant::now(),
        }
    }
    fn failed(&mut self, job: &Job, reason: &str) -> Duration {
        let now = Instant::now();
        let delay = self.delay;
        self.delay = (delay * 2).min(MAX_RETRY);
        // A busy database must not suppress the first panic diagnostic.
        let next = if reason == "panic" {
            &mut self.next_panic
        } else {
            &mut self.next_log
        };
        if now >= *next {
            eprintln!(
                "WARN: job {} failed ({reason}), retry in {delay:?}",
                job.name
            );
            *next = now + LOG_INTERVAL;
        }
        delay
    }
}

// Never log a dynamic business message or the original panic payload.
pub(super) fn category(error: &CoreError) -> &'static str {
    match error {
        CoreError::Busy => "busy",
        CoreError::Timeout => "timeout",
        CoreError::StaleFence => "stale fence",
        CoreError::Invalid => "invalid",
        CoreError::Unauthorized | CoreError::Forbidden => "access denied",
        CoreError::MissingService => "missing service",
        CoreError::Conflict => "conflict",
        CoreError::UnknownEffect => "unknown effect",
        CoreError::Internal => "internal",
        _ => "operation failed",
    }
}

// The default panic hook runs before catch_unwind and may print the payload.
// Only suppress it inside a guarded job poll. Preserve the host hook elsewhere.
tokio::task_local! {static IN_JOB: ();}
fn install_job_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if IN_JOB.try_with(|_| ()).is_err() {
                previous(info);
            }
        }));
    });
}

async fn supervise(state: AppState, context: WorkspaceContext, job: &'static Job) -> Result<()> {
    let store = state.store()?;
    let revoked = store.revoked();
    let mut retry = Retry::new();
    let fence = loop {
        let call = Call {
            deadline: Instant::now() + Duration::from_secs(2),
            cancel: state.shutdown.child_token(),
        };
        let result = tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            ()=state.shutdown.cancelled()=>return Ok(()),
            result=context.claim(store,&call)=>result,
        };
        match result {
            Ok(fence) => break fence,
            Err(error) => {
                let delay = retry.failed(job, category(&error));
                tokio::select! {
                    ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
                    ()=state.shutdown.cancelled()=>return Ok(()),
                    ()=sleep(delay)=>{},
                }
            }
        }
    };
    let notices = matches!(job.schedule, Schedule::Due).then(|| store.subscribe());
    run_loop(state, context, fence, job, revoked, notices).await
}

type Notices = tokio::sync::broadcast::Receiver<core_store::postgres::Notice>;

async fn run_loop(
    state: AppState,
    context: WorkspaceContext,
    fence: WriteFence,
    job: &'static Job,
    revoked: CancellationToken,
    notices: Option<Notices>,
) -> Result<()> {
    use futures_util::FutureExt;
    use std::panic::AssertUnwindSafe;
    install_job_hook();
    let mut retry = Retry::new();
    let mut recover = true;
    loop {
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if state.shutdown.is_cancelled() {
            return Ok(());
        }
        // Subscribe before reading due work. Coalesce all notifications
        // already covered by this tick, including a burst during backoff.
        let wake = notices.as_ref().map(Notices::resubscribe);
        let run = Run {
            state: state.clone(),
            context: context.clone(),
            fence: fence.clone(),
            stop: state.shutdown.child_token(),
            phase: if recover { Phase::Recover } else { Phase::Tick },
        };
        let attempt = IN_JOB.scope((), run_once(job, run, &revoked));
        let outcome = AssertUnwindSafe(attempt).catch_unwind().await;
        let (result, panic) = match outcome {
            Ok(result) => (result, false),
            Err(_) => (Err(CoreError::Internal), true),
        };
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        let reason = |e: &CoreError| if panic { "panic" } else { category(e) };
        if state.shutdown.is_cancelled() {
            if let Err(error) = &result {
                eprintln!("WARN: job {} drain failed ({})", job.name, reason(error));
            }
            return result.map(|_| ());
        }
        let mut earliest = Instant::now() + FIRST_RETRY;
        let (due, wait_for_notice, backoff) = match result {
            Ok(_) if recover => {
                retry.delay = FIRST_RETRY;
                recover = false;
                continue;
            }
            Ok(Some(next)) => {
                retry.delay = FIRST_RETRY;
                (next, wake, false)
            }
            Ok(None) => (
                Instant::now() + retry.failed(job, "missing due time"),
                None,
                false,
            ),
            Err(error) => {
                if panic {
                    recover = true;
                }
                let wake = wake.filter(|_| matches!(error, CoreError::Busy | CoreError::Timeout));
                let delay = retry.failed(job, reason(&error));
                earliest = Instant::now() + delay.min(WAKE_RETRY);
                (Instant::now() + delay, wake, true)
            }
        };
        tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            ()=state.shutdown.cancelled()=>return Ok(()),
            ()=tokio::time::sleep_until(due)=>{},
            ()=async {
                let lagged = notified(wait_for_notice, context.wid(), job.name).await;
                if backoff || lagged {
                    // Keep a burst (including our own commits) to one early retry.
                    tokio::time::sleep_until(earliest).await;
                }
            }=>{},
        }
    }
}

async fn run_once(job: &Job, run: Run, revoked: &CancellationToken) -> Result<Option<Instant>> {
    let stop = run.state.shutdown.clone();
    let _cancel = run.stop.clone().drop_guard();
    let mut work = (job.run)(run);
    tokio::select! {
        biased;
        ()=revoked.cancelled()=>Err(CoreError::StaleFence),
        ()=stop.cancelled()=>match job.stop {
            Stop::Cancel=>Ok(None),
            Stop::Drain(limit)=>tokio::select!{
                biased;
                ()=revoked.cancelled()=>Err(CoreError::StaleFence),
                result=timeout(limit,work)=>result.map_err(|_|CoreError::Timeout)?,
            }
        },
        result=&mut work=>result.map(|next|match job.schedule {
            Schedule::Every(period)=>Instant::now().checked_add(period),
            Schedule::Due=>next,
        }),
    }
}

/// Returns true if notices were lost: the caller must read the database again.
async fn notified(notices: Option<Notices>, wid: uuid::Uuid, topic: &'static str) -> bool {
    use tokio::sync::broadcast::error::RecvError;
    if let Some(mut rx) = notices {
        loop {
            match rx.recv().await {
                Ok(n) if n.wid == wid && n.topic == topic => return false,
                Ok(_) => continue,
                Err(RecvError::Lagged(_)) => return true,
                Err(RecvError::Closed) => break,
            }
        }
    }
    std::future::pending().await
}

#[cfg(test)]
mod tests;
