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
    /// Deadline-driven job (e.g. scheduled routines, approval expiry) that wakes
    /// early on matching commit notices and respects the exact returned `Instant`
    /// without idle backoff stretching.
    ExactDue,
    /// Like ExactDue, but the callback budgets its own DB sections. Recovery
    /// drains the same queue as a tick, so its returned deadline is authoritative.
    LongExactDue,
    /// Long-running turn/network job (e.g. LLM dispatch or auto-approval review)
    /// that wakes early on notices and backs off when idle, without holding a
    /// `JobConcurrency` DB-tick permit across its turn (preventing deadlock with
    /// sibling tool/outbox jobs).
    LongDue,
    /// Long-lived supervisor loop (e.g. persistent socket/channel manager) that
    /// stays alive until shutdown without holding a DB-tick concurrency permit
    /// across its lifetime; restarts after the given cooldown on clean exit.
    LongLived(Duration),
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
    /// Optional fine-grained commit notice topics that wake this job early.
    /// Empty defaults to `[self.name]` and never matches `"state"`.
    pub wake_topics: &'static [&'static str],
    /// Recover reconciles in-flight operations. Due jobs return the next
    /// wake-up time on each tick, including when their durable queue is empty.
    pub run: fn(Run) -> BoxFuture<'static, Result<Option<Instant>>>,
}

impl Job {
    pub fn matches_topic(&self, topic: &str) -> bool {
        if self.wake_topics.is_empty() {
            topic == self.name && topic != core_store::postgres::topics::STATE
        } else {
            self.wake_topics.contains(&topic)
        }
    }

    pub fn subscribes_state(&self) -> bool {
        self.wake_topics
            .contains(&core_store::postgres::topics::STATE)
    }

    pub fn uses_notices(&self) -> bool {
        matches!(
            self.schedule,
            Schedule::Due | Schedule::ExactDue | Schedule::LongDue | Schedule::LongExactDue
        ) || !self.wake_topics.is_empty()
    }

    pub fn uses_concurrency_limit(&self) -> bool {
        !matches!(
            self.schedule,
            Schedule::LongLived(_) | Schedule::LongDue | Schedule::LongExactDue
        )
    }

    pub fn uses_idle_backoff(&self) -> bool {
        matches!(self.schedule, Schedule::Due | Schedule::LongDue)
    }
}

/// Shared bounded concurrency limiter for background job DB ticks across one
/// or many workspaces (`MultiWorkspaceHost`), preserving shared `PgPool`
/// capacity for foreground HTTP requests.
///
/// Waiters queue cooperatively in FIFO order on the semaphore without dropping
/// their queue position or synthesizing `CoreError::Busy`. `acquire_timeout`
/// serves as a floor for slow-wait diagnostics (minimum 15s) rather than a
/// hard abort timeout.
#[derive(Clone)]
pub struct JobConcurrency {
    permits: std::sync::Arc<tokio::sync::Semaphore>,
    acquire_timeout: Duration,
    // Independent from DB permits. A slow provider must never prevent queue
    // dispatch, cancellation or another job from recording a finished result.
    effects: std::sync::Arc<tokio::sync::Semaphore>,
    // Preserve the bound on concurrent tool batches independently from
    // provider calls, which may themselves depend on tool completion.
    tools: std::sync::Arc<tokio::sync::Semaphore>,
}

impl JobConcurrency {
    pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(500);
    const MIN_SLOW_WAIT_WARN: Duration = Duration::from_secs(15);

    pub fn new(permits: std::sync::Arc<tokio::sync::Semaphore>) -> Self {
        let capacity = permits.available_permits().max(1);
        Self {
            effects: std::sync::Arc::new(tokio::sync::Semaphore::new(capacity)),
            tools: std::sync::Arc::new(tokio::sync::Semaphore::new(capacity)),
            permits,
            acquire_timeout: Self::DEFAULT_ACQUIRE_TIMEOUT,
        }
    }

    pub fn for_pool_size(pool_max_connections: u32) -> Self {
        let limit = (pool_max_connections / 2).max(4) as usize;
        Self::new(std::sync::Arc::new(tokio::sync::Semaphore::new(limit)))
    }

    /// Bounds concurrent background DB ticks by both half the shared pool and
    /// host CPU capacity (`cpu_count * 2`, floor `2`), preventing multi-workspace
    /// cold-start/background bursts from saturating small VMs (e.g. 2 vCPU) into
    /// PostgreSQL `transaction_timeout` cascades.
    pub fn for_host(pool_max_connections: u32, cpu_count: usize) -> Self {
        let pool_budget = (pool_max_connections / 2).max(2) as usize;
        let cpu_budget = cpu_count.saturating_mul(2).max(2);
        let limit = pool_budget.min(cpu_budget);
        Self::new(std::sync::Arc::new(tokio::sync::Semaphore::new(limit)))
    }

    pub fn for_pool_and_cpus(pool_max_connections: u32) -> Self {
        let cpus = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(2);
        Self::for_host(pool_max_connections, cpus)
    }

    pub fn with_acquire_timeout(mut self, acquire_timeout: Duration) -> Self {
        self.acquire_timeout = acquire_timeout;
        self
    }

    pub fn semaphore(&self) -> &std::sync::Arc<tokio::sync::Semaphore> {
        &self.permits
    }

    /// Cooperatively acquires a bounded background DB-tick permit in FIFO order.
    /// Callers in `LongDue`/`LongLived` loops must drop the returned permit
    /// immediately after their short DB scan/claim, never holding it across
    /// network, LLM, or channel I/O.
    pub async fn acquire_permit(
        &self,
        job_name: &str,
        revoked: &CancellationToken,
        shutdown: &CancellationToken,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let acquire = self.permits.clone().acquire_owned();
        tokio::pin!(acquire);
        let slow_warn = self.acquire_timeout.max(Self::MIN_SLOW_WAIT_WARN);
        let mut warned = false;
        loop {
            tokio::select! {
                biased;
                () = revoked.cancelled() => return Err(CoreError::StaleFence),
                () = shutdown.cancelled() => return Ok(None),
                result = &mut acquire => {
                    return match result {
                        Ok(permit) => Ok(Some(permit)),
                        Err(_) => Err(CoreError::Busy),
                    };
                }
                () = sleep(slow_warn), if !warned => {
                    warned = true;
                    eprintln!(
                        "WARN: job {job_name} waiting over {slow_warn:?} for concurrency permit"
                    );
                }
            }
        }
    }
}

/// Acquires a bounded background DB-tick permit when `JobConcurrency` is
/// installed on `state`. Intended for `LongDue`/`LongLived` loops to throttle
/// their short DB poll/recovery transactions without holding permits across I/O.
pub async fn acquire_db_permit(
    state: &AppState,
    job_name: &str,
    revoked: &CancellationToken,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    let Some(limiter) = state.optional_service::<JobConcurrency>() else {
        return Ok(None);
    };
    limiter
        .acquire_permit(job_name, revoked, &state.shutdown)
        .await
}

impl Run {
    pub async fn db_permit(&self, name: &str) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        acquire_db_permit(&self.state, name, &self.state.store()?.revoked()).await
    }

    /// Acquire outside DB transactions, before irreversible work is claimed.
    pub async fn effect_permit(&self) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        self.acquire_external(|limit| limit.effects.clone()).await
    }

    pub async fn tool_permit(&self) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        self.acquire_external(|limit| limit.tools.clone()).await
    }

    async fn acquire_external(
        &self,
        select: fn(&JobConcurrency) -> std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let Some(limit) = self.state.optional_service::<JobConcurrency>() else {
            return Ok(None);
        };
        let revoked = self.state.store()?.revoked();
        tokio::select! {
            biased;
            () = revoked.cancelled() => Err(CoreError::StaleFence),
            () = self.stop.cancelled() => Err(CoreError::Busy),
            p = select(&limit).acquire_owned() => p.map(Some).map_err(|_| CoreError::Busy),
        }
    }
}

/// Deterministic per-(workspace, job) startup jitter in `[0, max)` for
/// `LongLived` loops that want to stagger their initial DB scan across workspaces.
pub fn startup_jitter(wid: uuid::Uuid, name: &str, max: Duration) -> Duration {
    let cap_ms = max.as_millis().min(u128::from(u64::MAX)) as u64;
    if cap_ms <= 1 {
        return Duration::ZERO;
    }
    Duration::from_millis(job_hash(wid, name) % cap_ms)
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
            || matches!(job.schedule, Schedule::Every(d) | Schedule::LongLived(d) if d.is_zero())
            || job.wake_topics.iter().any(|topic| topic.is_empty())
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
/// Upper bound for deterministic per-(workspace, job) startup stagger on
/// normal background jobs so multi-workspace restarts spread out cleanly.
const MAX_STARTUP_STAGGER: Duration = Duration::from_secs(10);
/// Tight stagger cap for latency-sensitive interactive and exact-deadline jobs.
const MAX_INTERACTIVE_STARTUP_STAGGER: Duration = Duration::from_secs(2);
/// Deferred startup window `[MIN, MAX)` for non-urgent housekeeping/maintenance
/// scans so they do not compete with interactive reconnects and recovery on boot.
const MIN_DEFERRED_STARTUP_STAGGER: Duration = Duration::from_secs(2);
const MAX_DEFERRED_STARTUP_STAGGER: Duration = Duration::from_secs(30);
/// New work ends a long backoff early, but never adds to a busy database.
const WAKE_RETRY: Duration = Duration::from_secs(2);
/// Upper bound for idle workspace fallback polling on `Schedule::Due` jobs.
/// Real work still wakes in milliseconds via matching commit notices.
const MAX_IDLE_BACKOFF: Duration = Duration::from_secs(90);
/// Delays at or below this threshold indicate immediate follow-up work and
/// reset idle backoff.
const BUSY_DELAY_THRESHOLD: Duration = Duration::from_millis(50);
/// Tolerance when deciding whether a returned delay shrank because a real
/// scheduled deadline is approaching.
const IDLE_DELAY_JITTER: Duration = Duration::from_millis(250);

struct IdleBackoff {
    streak: u32,
    last_base: Option<Duration>,
}

impl IdleBackoff {
    fn new() -> Self {
        Self {
            streak: 0,
            last_base: None,
        }
    }

    fn reset(&mut self) {
        self.streak = 0;
        self.last_base = None;
    }

    fn schedule(&mut self, now: Instant, next: Instant, woke_by_timer: bool) -> Instant {
        let base = next.saturating_duration_since(now);
        if base <= BUSY_DELAY_THRESHOLD {
            self.reset();
            return next;
        }
        if !woke_by_timer {
            self.streak = 0;
            self.last_base = Some(base);
            return next;
        }
        if let Some(prev) = self.last_base
            && base + IDLE_DELAY_JITTER < prev
        {
            self.streak = 0;
            self.last_base = Some(base);
            return next;
        }
        self.last_base = Some(base);
        self.streak = self.streak.saturating_add(1).min(8);
        if base >= MAX_IDLE_BACKOFF {
            return next;
        }
        let mult = 1u32 << self.streak.min(7);
        let stretched = base.saturating_mul(mult).min(MAX_IDLE_BACKOFF);
        now + stretched
    }
}

fn job_hash(wid: uuid::Uuid, name: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in wid.as_bytes().iter().chain(name.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn mix_u64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn is_interactive_startup_job(name: &str) -> bool {
    matches!(
        name,
        "runtime.dispatch"
            | "runtime.tool"
            | "runtime.stop"
            | "push.send"
            | "cli.queue"
            | "cli.requests"
            | "identity.callbacks"
    )
}

fn is_deferred_startup_job(name: &str) -> bool {
    matches!(
        name,
        "memory.health"
            | "library.index"
            | "library.reminders"
            | "library.drafts"
            | "library.matters"
            | "models.recover"
            | "runtime.maintenance"
            | "runtime.prune"
            | "queue.prune"
            | "sync.prune"
            | "cli.image_sweep"
            | "wecom.delivery"
            | "feishu.maintenance"
            | "feishu.groups"
            | "feishu.profile"
            | "dictation.cleanup"
            | "dictation.recover"
    )
}

fn startup_stagger(wid: uuid::Uuid, name: &str, schedule: &Schedule) -> Duration {
    if matches!(schedule, Schedule::LongLived(_)) {
        return Duration::ZERO;
    }
    let (floor, cap) = match schedule {
        Schedule::LongLived(_) => unreachable!(),
        Schedule::ExactDue if is_deferred_startup_job(name) => {
            (MIN_DEFERRED_STARTUP_STAGGER, MAX_DEFERRED_STARTUP_STAGGER)
        }
        Schedule::LongExactDue if matches!(name, "cli.translation" | "cli.fork") => {
            (Duration::ZERO, MAX_STARTUP_STAGGER)
        }
        Schedule::ExactDue | Schedule::LongExactDue => {
            (Duration::ZERO, MAX_INTERACTIVE_STARTUP_STAGGER)
        }
        Schedule::Every(period) if is_interactive_startup_job(name) => (
            Duration::ZERO,
            (*period).min(MAX_INTERACTIVE_STARTUP_STAGGER),
        ),
        Schedule::Every(period) if is_deferred_startup_job(name) => {
            let cap = (*period).min(MAX_DEFERRED_STARTUP_STAGGER);
            let floor = if cap > MIN_DEFERRED_STARTUP_STAGGER {
                MIN_DEFERRED_STARTUP_STAGGER
            } else {
                Duration::ZERO
            };
            (floor, cap)
        }
        Schedule::Every(period) => (Duration::ZERO, (*period).min(MAX_STARTUP_STAGGER)),
        Schedule::Due | Schedule::LongDue if is_interactive_startup_job(name) => {
            (Duration::ZERO, MAX_INTERACTIVE_STARTUP_STAGGER)
        }
        Schedule::Due | Schedule::LongDue if is_deferred_startup_job(name) => {
            (MIN_DEFERRED_STARTUP_STAGGER, MAX_DEFERRED_STARTUP_STAGGER)
        }
        Schedule::Due | Schedule::LongDue => (Duration::ZERO, MAX_STARTUP_STAGGER),
    };
    let span = cap.saturating_sub(floor);
    let span_ms = span.as_millis().min(u128::from(u64::MAX)) as u64;
    if span_ms <= 1 {
        return floor;
    }
    floor + Duration::from_millis(job_hash(wid, name) % span_ms)
}

struct Retry {
    delay: Duration,
    next_log: Instant,
    next_panic: Instant,
    busy_streak: u32,
    attempt: u64,
    jitter_seed: Option<u64>,
}
impl Retry {
    fn new() -> Self {
        Self {
            delay: FIRST_RETRY,
            next_log: Instant::now(),
            next_panic: Instant::now(),
            busy_streak: 0,
            attempt: 0,
            jitter_seed: None,
        }
    }
    fn with_jitter(wid: uuid::Uuid, name: &str) -> Self {
        Self {
            jitter_seed: Some(job_hash(wid, name)),
            ..Self::new()
        }
    }
    fn reset(&mut self) {
        self.delay = FIRST_RETRY;
        self.busy_streak = 0;
    }
    #[cfg(test)]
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
    /// Production retry policy: applies bounded deterministic jitter (when
    /// configured) so contending siblings spread out instead of colliding again,
    /// and suppresses `WARN` on a single transient `"busy"` blip that recovers
    /// on the next retry while always logging repeated `"busy"` streaks or any
    /// non-`"busy"` error immediately (throttled to `LOG_INTERVAL`).
    fn record_failure(&mut self, job: &Job, reason: &str) -> (Duration, bool) {
        let now = Instant::now();
        let base = self.delay;
        self.delay = (base * 2).min(MAX_RETRY);
        self.attempt = self.attempt.wrapping_add(1);
        let delay = if let Some(seed) = self.jitter_seed {
            let base_ms = base.as_millis().min(u128::from(u64::MAX)) as u64;
            let span_ms = (base_ms / 2).max(1);
            let jitter_ms =
                mix_u64(seed ^ self.attempt.wrapping_mul(0x9e37_79b9_7f4a_7c15)) % span_ms;
            base.saturating_add(Duration::from_millis(jitter_ms))
                .min(MAX_RETRY)
        } else {
            base
        };
        if reason == "busy" {
            self.busy_streak = self.busy_streak.saturating_add(1);
        } else {
            self.busy_streak = 0;
        }
        let suppress_transient_busy = reason == "busy" && self.busy_streak == 1;
        // A busy database must not suppress the first panic diagnostic.
        let next = if reason == "panic" {
            &mut self.next_panic
        } else {
            &mut self.next_log
        };
        let mut logged = false;
        if !suppress_transient_busy && now >= *next {
            eprintln!(
                "WARN: job {} failed ({reason}), retry in {delay:?}",
                job.name
            );
            *next = now + LOG_INTERVAL;
            logged = true;
        }
        (delay, logged)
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
    // Subscribe before startup stagger so live commit notices wake relevant
    // jobs immediately if real user traffic arrives right after a restart.
    let notices = job.uses_notices().then(|| {
        if job.subscribes_state() {
            store.subscribe()
        } else {
            store.subscribe_topics()
        }
    });
    let stagger = startup_stagger(context.wid(), job.name, &job.schedule);
    if !stagger.is_zero() {
        let wake = notices.as_ref().map(Notices::resubscribe);
        tokio::select! {
            biased;
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            () = state.shutdown.cancelled() => return Ok(()),
            () = sleep(stagger) => {},
            _ = notified(wake, context.wid(), job) => {},
        }
    }
    let mut retry = Retry::with_jitter(context.wid(), job.name);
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
                let (delay, _) = retry.record_failure(job, category(&error));
                tokio::select! {
                    ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
                    ()=state.shutdown.cancelled()=>return Ok(()),
                    ()=sleep(delay)=>{},
                }
            }
        }
    };
    run_loop_inner(state, context, fence, job, revoked, notices, true).await
}

type Notices = tokio::sync::broadcast::Receiver<core_store::postgres::Notice>;

async fn acquire_job_permit(
    state: &AppState,
    job: &Job,
    revoked: &CancellationToken,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    if !job.uses_concurrency_limit() {
        return Ok(None);
    }
    acquire_db_permit(state, job.name, revoked).await
}

#[cfg(test)]
async fn run_loop(
    state: AppState,
    context: WorkspaceContext,
    fence: WriteFence,
    job: &'static Job,
    revoked: CancellationToken,
    notices: Option<Notices>,
) -> Result<()> {
    run_loop_inner(state, context, fence, job, revoked, notices, false).await
}

async fn run_loop_inner(
    state: AppState,
    context: WorkspaceContext,
    fence: WriteFence,
    job: &'static Job,
    revoked: CancellationToken,
    notices: Option<Notices>,
    jitter: bool,
) -> Result<()> {
    use futures_util::FutureExt;
    use std::panic::AssertUnwindSafe;
    install_job_hook();
    let mut retry = if jitter {
        Retry::with_jitter(context.wid(), job.name)
    } else {
        Retry::new()
    };
    let mut idle = IdleBackoff::new();
    let mut woke_by_timer = false;
    let mut recover = true;
    loop {
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if state.shutdown.is_cancelled() {
            return Ok(());
        }
        // Subscribe before acquiring the concurrency permit and reading due
        // work so no matching commit notice is missed while queued.
        let wake = notices.as_ref().map(Notices::resubscribe);
        let permit = match acquire_job_permit(&state, job, &revoked).await {
            Ok(permit) => permit,
            Err(CoreError::StaleFence) => return Err(CoreError::StaleFence),
            Err(error) => {
                idle.reset();
                woke_by_timer = false;
                let (delay, _) = retry.record_failure(job, category(&error));
                let earliest = Instant::now() + delay.min(WAKE_RETRY);
                let due = Instant::now() + delay;
                tokio::select! {
                    biased;
                    () = revoked.cancelled() => return Err(CoreError::StaleFence),
                    () = state.shutdown.cancelled() => return Ok(()),
                    () = tokio::time::sleep_until(due) => {},
                    () = async {
                        let _ = notified(wake, context.wid(), job).await;
                        tokio::time::sleep_until(earliest).await;
                    } => {},
                }
                continue;
            }
        };
        if revoked.is_cancelled() {
            drop(permit);
            return Err(CoreError::StaleFence);
        }
        if state.shutdown.is_cancelled() {
            drop(permit);
            return Ok(());
        }
        let run = Run {
            state: state.clone(),
            context: context.clone(),
            fence: fence.clone(),
            stop: state.shutdown.child_token(),
            phase: if recover { Phase::Recover } else { Phase::Tick },
        };
        let attempt = IN_JOB.scope((), run_once(job, run, &revoked));
        let outcome = AssertUnwindSafe(attempt).catch_unwind().await;
        // Release the concurrency permit immediately after the tick (even on
        // unwind), before sleeping or waiting for notices.
        drop(permit);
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
            // Exact schedulers that already did their work in Recover
            // return a deadline. A recovery-only pass still requests a Tick.
            Ok(next)
                if recover
                    && (next.is_none()
                        || !matches!(
                            job.schedule,
                            Schedule::ExactDue | Schedule::LongExactDue
                        )) =>
            {
                retry.reset();
                idle.reset();
                woke_by_timer = false;
                recover = false;
                continue;
            }
            Ok(Some(next)) => {
                recover = false;
                retry.reset();
                let due = if job.uses_idle_backoff() {
                    idle.schedule(Instant::now(), next, woke_by_timer)
                } else {
                    next
                };
                (due, wake, false)
            }
            Ok(None) => {
                idle.reset();
                let (delay, _) = retry.record_failure(job, "missing due time");
                (Instant::now() + delay, None, false)
            }
            Err(error) => {
                idle.reset();
                if panic {
                    recover = true;
                }
                let wake = wake.filter(|_| matches!(error, CoreError::Busy | CoreError::Timeout));
                let (delay, _) = retry.record_failure(job, reason(&error));
                earliest = Instant::now() + delay.min(WAKE_RETRY);
                (Instant::now() + delay, wake, true)
            }
        };
        tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            ()=state.shutdown.cancelled()=>return Ok(()),
            ()=tokio::time::sleep_until(due)=>{
                woke_by_timer = !backoff;
            },
            ()=async {
                let lagged = notified(wait_for_notice, context.wid(), job).await;
                if backoff || lagged {
                    // Keep a burst (including our own commits) to one early retry.
                    tokio::time::sleep_until(earliest).await;
                }
            }=>{
                woke_by_timer = false;
                idle.reset();
            },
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
            Schedule::Every(period)|Schedule::LongLived(period)=>Instant::now().checked_add(period),
            Schedule::Due|Schedule::ExactDue|Schedule::LongDue|Schedule::LongExactDue=>next,
        }),
    }
}

/// Returns true if notices were lost: the caller must read the database again.
async fn notified(notices: Option<Notices>, wid: uuid::Uuid, job: &Job) -> bool {
    use tokio::sync::broadcast::error::RecvError;
    if let Some(mut rx) = notices {
        loop {
            match rx.recv().await {
                Ok(n) if n.wid == wid && job.matches_topic(n.topic) => return false,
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
