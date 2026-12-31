use super::*;
use core_domain::domains::conversations::now as epoch_now;
use core_store::domains::runtime::{ClaimMetrics, RuntimeWatch, bridge::PromptCache};
use futures_util::FutureExt;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast::error::RecvError},
    task::{Id, JoinError},
    time::sleep_until,
};

mod admission;
#[cfg(test)]
mod tests;

const RECHECK: Duration = Duration::from_secs(2);
const MAX_DELAY: Duration = Duration::from_secs(30);
/// Workspace answer concurrency = 3; automated tasks are capped at 2 so interactive users
/// always have at least 1 reserved slot and may use all 3 slots.
pub(crate) const AUTO_ANSWER_MAX_SLOTS: usize = 2;
const RECALL_TOTAL_PERMITS: usize = 4;
const RECALL_AUTO_MAX_PERMITS: usize = 2;

/// Computes pure pre-claim queue wait time excluding memory recall duration so `queue_ms`
/// and `recall_ms` stay strictly disjoint and never double-count recall time.
pub(crate) fn compute_pure_queue_ms(
    created_at_ms: i64,
    claim_ready_ms: i64,
    recall_ms: Option<i64>,
) -> i64 {
    let total_pre_claim = claim_ready_ms.saturating_sub(created_at_ms).max(0);
    total_pre_claim.saturating_sub(recall_ms.unwrap_or(0).max(0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchStage {
    Scan,
    SlotWait,
    Recall,
    WriteOpen,
    Claim,
    Register,
    Commit,
    Execute,
}

impl DispatchStage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::SlotWait => "slot_wait",
            Self::Recall => "recall",
            Self::WriteOpen => "write_open",
            Self::Claim => "claim",
            Self::Register => "register",
            Self::Commit => "commit",
            Self::Execute => "execute",
        }
    }
}

struct Retry {
    at: Instant,
    delay: Duration,
}

impl Retry {
    fn after(previous: Option<&Self>) -> Self {
        let delay = previous.map_or(RECHECK, |p| (p.delay * 2).min(MAX_DELAY));
        Self {
            at: Instant::now() + delay,
            delay,
        }
    }
}

enum Completion {
    Done,
    Skipped,
    #[allow(dead_code)]
    Topic(CoreError),
    TopicAt(DispatchStage, CoreError),
    StoreAt(DispatchStage, CoreError),
}

struct RecallPermit {
    _total: OwnedSemaphorePermit,
    _auto: Option<OwnedSemaphorePermit>,
}

struct UserWaiterGuard<'a> {
    counter: &'a AtomicUsize,
    notify: &'a Notify,
}

impl<'a> UserWaiterGuard<'a> {
    fn enter(counter: &'a AtomicUsize, notify: &'a Notify) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter, notify }
    }
}

impl Drop for UserWaiterGuard<'_> {
    fn drop(&mut self) {
        if self.counter.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.notify.notify_waiters();
        }
    }
}

// A queue already excludes its in-flight conversations. Bound the number
// preparing or waiting for admission separately from real runner resources,
// while protecting interactive user priority in both recall and execution.
struct RecallPool {
    preparing: Arc<Semaphore>,
    auto_preparing: Arc<Semaphore>,
    user_recall_waiters: AtomicUsize,
    user_recall_clear: Notify,
    auto_exec_slots: Arc<Semaphore>,
    user_exec_waiters: AtomicUsize,
    user_exec_clear: Notify,
    recent: std::sync::Mutex<HashMap<String, (Instant, Vec<String>)>>,
}
impl Default for RecallPool {
    fn default() -> Self {
        Self {
            preparing: Arc::new(Semaphore::new(RECALL_TOTAL_PERMITS)),
            auto_preparing: Arc::new(Semaphore::new(RECALL_AUTO_MAX_PERMITS)),
            user_recall_waiters: AtomicUsize::new(0),
            user_recall_clear: Notify::new(),
            auto_exec_slots: Arc::new(Semaphore::new(AUTO_ANSWER_MAX_SLOTS)),
            user_exec_waiters: AtomicUsize::new(0),
            user_exec_clear: Notify::new(),
            recent: Default::default(),
        }
    }
}
impl RecallPool {
    fn try_acquire_recall(&self, is_user: bool) -> Option<RecallPermit> {
        if is_user {
            let total = self.preparing.clone().try_acquire_owned().ok()?;
            return Some(RecallPermit {
                _total: total,
                _auto: None,
            });
        }
        // Interactive users waiting for recall always go ahead of automated tasks.
        if self.user_recall_waiters.load(Ordering::Acquire) > 0 {
            return None;
        }
        let auto = self.auto_preparing.clone().try_acquire_owned().ok()?;
        let Ok(total) = self.preparing.clone().try_acquire_owned() else {
            drop(auto);
            return None;
        };
        Some(RecallPermit {
            _total: total,
            _auto: Some(auto),
        })
    }

    async fn wait_for_recall_capacity(&self, is_user: bool) {
        if is_user {
            let _guard = UserWaiterGuard::enter(&self.user_recall_waiters, &self.user_recall_clear);
            let _ = self.preparing.acquire().await;
            return;
        }
        loop {
            if self.user_recall_waiters.load(Ordering::Acquire) > 0 {
                self.user_recall_clear.notified().await;
                continue;
            }
            if let Ok(auto) = self.auto_preparing.acquire().await {
                if self.user_recall_waiters.load(Ordering::Acquire) == 0
                    && let Ok(total) = self.preparing.acquire().await
                {
                    drop((total, auto));
                    return;
                }
                drop(auto);
            } else {
                return;
            }
        }
    }

    async fn wait_for_user_exec_priority(&self) {
        while self.user_exec_waiters.load(Ordering::Acquire) > 0 {
            let notified = self.user_exec_clear.notified();
            if self.user_exec_waiters.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
    }

    fn cached(&self, key: &str) -> Option<Vec<String>> {
        let mut entries = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, (expiry, _)| *expiry > Instant::now());
        entries.get(key).map(|(_, ids)| ids.clone())
    }
    fn remember(&self, key: String, ids: &[String]) {
        let mut entries = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= 64
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(key, (Instant::now() + MAX_DELAY, ids.to_vec()));
    }
}

#[derive(Default)]
struct Queue {
    recall: Arc<RecallPool>,
    active: JoinSet<Completion>,
    running: HashMap<Id, String>,
    running_auto: HashSet<Id>,
    retries: HashMap<String, Retry>,
    database: Option<Retry>,
    new_failures: usize,
    warn_after: Option<Instant>,
}

impl Queue {
    fn excluded(&self, now: Instant) -> Vec<String> {
        self.running
            .values()
            .chain(
                self.retries
                    .iter()
                    .filter(|(_, r)| r.at > now)
                    .map(|(topic, _)| topic),
            )
            .cloned()
            .collect()
    }

    fn warn(&mut self, stage: DispatchStage, error: &CoreError) {
        let now = Instant::now();
        if self.warn_after.is_none_or(|at| at <= now) {
            let category = error.diagnostic_category();
            eprintln!(
                "WARN: runtime dispatch failed stage={} category={category}",
                stage.as_str()
            );
            self.warn_after = Some(now + MAX_DELAY);
        }
    }

    fn unavailable(&mut self, error: CoreError) -> Result<()> {
        self.unavailable_at(DispatchStage::Scan, error)
    }

    fn unavailable_at(&mut self, stage: DispatchStage, error: CoreError) -> Result<()> {
        if matches!(
            error,
            CoreError::StaleFence | CoreError::Unauthorized | CoreError::Forbidden
        ) || self.active.is_empty() && self.retries.is_empty()
        {
            // With no work to drain the job controller owns store retries.
            return Err(error);
        }
        self.warn(stage, &error);
        self.database = Some(Retry::after(self.database.as_ref()));
        Ok(())
    }

    fn finished(&mut self, joined: std::result::Result<(Id, Completion), JoinError>) -> Result<()> {
        let (id, result) = joined
            .unwrap_or_else(|e| (e.id(), Completion::TopicAt(DispatchStage::Execute, CoreError::Internal)));
        let topic = self.running.remove(&id).ok_or(CoreError::Internal)?;
        self.running_auto.remove(&id);
        match result {
            Completion::StoreAt(stage, error) => return self.unavailable_at(stage, error),
            Completion::Topic(error) => {
                self.record_topic_failure(topic, DispatchStage::Execute, error)
            }
            Completion::TopicAt(stage, error) => self.record_topic_failure(topic, stage, error),
            Completion::Skipped => {
                // The transaction may have parked/denied/deferred the row,
                // or lost an optimistic race. Don't repeatedly pick it up.
                self.retries.insert(
                    topic,
                    Retry {
                        at: Instant::now() + RECHECK,
                        delay: RECHECK,
                    },
                );
            }
            Completion::Done => {
                self.new_failures = 0;
                self.retries.remove(&topic);
            }
        }
        Ok(())
    }

    fn record_topic_failure(&mut self, topic: String, stage: DispatchStage, error: CoreError) {
        self.warn(stage, &error);
        // Never replay a failed write or external effect. After the
        // delay only a fresh, still-eligible queue entry may start.
        let retry = Retry::after(self.retries.get(&topic));
        // Bound a burst of failing writes across different topics.
        // A single persistent failure never trips this limit.
        if self.retries.insert(topic, retry).is_none() {
            self.new_failures += 1;
        }
        if self.new_failures >= 8 {
            self.new_failures = 0;
            self.database = Some(Retry::after(self.database.as_ref()));
        }
    }

    async fn launch(&mut self, driver: &Driver, maintenance: bool) -> Result<Step> {
        let revoked = driver.store.revoked();
        let mut watch = RuntimeWatch::new(driver.ctx.wid());
        let scan = Instant::now();
        let excluded = self.excluded(scan);
        let allow_auto = maintenance
            || (self.running_auto.len() < AUTO_ANSWER_MAX_SLOTS
                && self.recall.auto_exec_slots.available_permits() > 0);
        let (read, candidate) = {
            let job_name = if maintenance { MAINTAIN } else { DISPATCH };
            let _permit = if let Some(limit) = &driver.job_concurrency {
                limit
                    .acquire_permit(job_name, &revoked, &driver.stop)
                    .await?
            } else {
                None
            };
            if driver.stop.is_cancelled() {
                return Ok(Step::Empty);
            }
            let mut read = driver.store.read(&driver.ctx).await?;
            let candidate = read
                .due_run_scoped(maintenance, &excluded, allow_auto)
                .await?;
            (read, candidate)
        };
        let Some(candidate) = candidate else {
            // Expired entries which disappeared (including reaped leases)
            // need no retry. Keep the delay history of in-flight attempts.
            self.retries
                .retain(|key, r| r.at > scan || self.running.values().any(|k| k == key));
            if self.active.is_empty() {
                self.database = None;
                self.new_failures = 0;
            }
            return Ok(Step::Empty);
        };
        let mode = if maintenance {
            Mode::Maintain
        } else {
            Mode::Answer
        };
        let is_user = maintenance || candidate.is_user();
        let pool = self.recall.clone();
        // Auto tasks acquire an auto execution cap permit before consuming recall or chat capacity
        // so interactive users always keep at least 1 of the 3 workspace answer slots.
        let auto_exec_permit = if !maintenance && !is_user {
            let Ok(permit) = pool.auto_exec_slots.clone().try_acquire_owned() else {
                drop(read);
                return Ok(Step::Empty);
            };
            Some(permit)
        } else {
            None
        };
        let speculative = !maintenance && driver.memory.is_some() && driver.vault.is_some();
        let (ticket, read, permit) = if speculative {
            let Some(permit) = pool.try_acquire_recall(is_user) else {
                drop(read);
                drop(auto_exec_permit);
                // Never keep a read snapshot waiting behind other lookups.
                tokio::select! {
                    biased;
                    () = revoked.cancelled()=>return Err(CoreError::StaleFence),
                    () = driver.stop.cancelled()=>(),
                    Some(joined) = self.active.join_next_with_id()=> self.finished(joined)?,
                    () = pool.wait_for_recall_capacity(is_user)=>(),
                }
                return Ok(Step::Rescan);
            };
            (None, Some(read), Some(permit))
        } else {
            let waiting = async {
                if !maintenance && is_user {
                    let _guard =
                        UserWaiterGuard::enter(&pool.user_exec_waiters, &pool.user_exec_clear);
                    driver.engine.supervisor.reserve(mode).await
                } else if !maintenance {
                    pool.wait_for_user_exec_priority().await;
                    driver.engine.supervisor.reserve(mode).await
                } else {
                    driver.engine.supervisor.reserve(mode).await
                }
            };
            tokio::pin!(waiting);
            if let Some(result) = waiting.as_mut().now_or_never() {
                (Some(result?), Some(read), None)
            } else {
                drop(read);
                let Some(ticket) = self
                    .wait_for_slot(waiting, &mut watch, &driver.stop, &revoked)
                    .await?
                else {
                    drop(auto_exec_permit);
                    return Ok(Step::Rescan);
                };
                (Some(ticket), None, None)
            }
        };
        let topic = candidate.conversation().to_owned();
        let is_auto_task = !maintenance && !is_user;
        let lane = driver.clone();
        let work = async move {
            let _auto_exec = auto_exec_permit;
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            let mut recall_ms: Option<i64> = None;
            if !maintenance && let Some(vault) = &lane.vault {
                let recall_started = Instant::now();
                // Speculation cannot fail a task or bypass the normal denial/defer path.
                let mut read = match read {
                    Some(read) => read,
                    None => match lane.store.read(&lane.ctx).await {
                        Ok(read) => read,
                        Err(e) => return Completion::StoreAt(DispatchStage::Recall, e),
                    },
                };
                let read = if candidate.prepare_prompt(&mut read, vault).await.is_err() {
                    PromptCache::disable();
                    // A failed SQL statement can abort the entire snapshot.
                    drop(read);
                    eprintln!("memory.recall: prompt_projection_failed");
                    match lane.store.read(&lane.ctx).await {
                        Ok(snapshot) => Some(snapshot),
                        Err(_) => {
                            eprintln!("memory.recall: skipped reason=snapshot_unavailable");
                            None
                        }
                    }
                } else {
                    Some(read)
                };
                if let (Some(config), Some(mut snapshot)) = (&lane.memory, read) {
                    let input = candidate.recall_query(&mut snapshot, vault).await;
                    drop(snapshot);
                    match input {
                        Ok(Some((bot, query, key))) => {
                            if let Some(ids) = pool.cached(&key) {
                                PromptCache::ranked_references(ids);
                            } else {
                                tokio::select! {
                                    biased;
                                    ()=lane.stop.cancelled()=>return Completion::Done,
                                    ()=revoked.cancelled()=>return Completion::Done,
                                    ()=watch.changed()=>return Completion::Done,
                                    ranked=crate::domains::memory::task_references(&lane.store,&lane.ctx,config,vault,&bot,&query)=>{
                                        if let Some(refs)=ranked {
                                            pool.remember(key,&refs);
                                            PromptCache::ranked_references(refs);
                                        } else {
                                            eprintln!("memory.recall: skipped reason=lookup_unavailable");
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => (),
                        Err(_) => {
                            eprintln!("memory.recall: skipped reason=eligibility_unavailable")
                        }
                    }
                }
                recall_ms = Some(recall_started.elapsed().as_millis().min(i64::MAX as u128) as i64);
            } else {
                drop(read);
            }
            // No network lookup or read transaction after runner admission.
            let ticket = match ticket {
                Some(ticket) => ticket,
                None => {
                    let reserve = async {
                        if !maintenance && is_user {
                            let _guard = UserWaiterGuard::enter(
                                &pool.user_exec_waiters,
                                &pool.user_exec_clear,
                            );
                            lane.engine.supervisor.reserve(mode).await
                        } else if !maintenance {
                            pool.wait_for_user_exec_priority().await;
                            lane.engine.supervisor.reserve(mode).await
                        } else {
                            lane.engine.supervisor.reserve(mode).await
                        }
                    };
                    tokio::select! {
                        biased;
                        ()=lane.stop.cancelled()=>return Completion::Done,
                        ()=revoked.cancelled()=>return Completion::Done,
                        ()=watch.changed()=>return Completion::Done,
                        result=reserve=> match result {
                            Ok(ticket)=>ticket,
                            Err(e)=>return Completion::StoreAt(DispatchStage::SlotWait, e),
                        }
                    }
                }
            };
            drop(permit);
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            let queue_ms = (!maintenance)
                .then(|| compute_pure_queue_ms(candidate.created_at(), epoch_now(), recall_ms));
            let metrics = ClaimMetrics {
                queue_ms,
                recall_ms,
            };
            let scope = lane.scope().await;
            let mut tx = match lane.store.write(&lane.ctx, &lane.fence).await {
                Ok(tx) => tx,
                Err(e) => return Completion::StoreAt(DispatchStage::WriteOpen, e),
            };
            let claim = match tx
                .claim_candidate_with_metrics(candidate, metrics, &*lane.engine.ports)
                .await
            {
                Ok(claim) => claim,
                Err(CoreError::StaleFence) => {
                    return Completion::StoreAt(DispatchStage::Claim, CoreError::StaleFence);
                }
                Err(e) => return Completion::TopicAt(DispatchStage::Claim, e),
            };
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            // Register before COMMIT can yield or lose its reply. A rollback
            // leaves no matching lease and the completion job is a no-op.
            let claim = match claim {
                Some((run, plan)) => match scope.claiming(run) {
                    Ok(worker) => Some((worker, plan)),
                    Err(e) => return Completion::TopicAt(DispatchStage::Register, e),
                },
                None => None,
            };
            if let Err(e) = tx.commit().await {
                return match e {
                    CoreError::StaleFence | CoreError::Forbidden | CoreError::Unauthorized => {
                        Completion::StoreAt(DispatchStage::Commit, e)
                    }
                    _ => Completion::TopicAt(DispatchStage::Commit, e),
                };
            }
            let Some((worker, plan)) = claim else {
                return Completion::Skipped;
            };
            match lane.work_registered(worker, plan, ticket).await {
                Ok(()) => Completion::Done,
                Err(CoreError::StaleFence) => {
                    Completion::StoreAt(DispatchStage::Execute, CoreError::StaleFence)
                }
                Err(e) => Completion::TopicAt(DispatchStage::Execute, e),
            }
        };
        let handle = self.active.spawn(PromptCache::scope(work));
        let id = handle.id();
        self.running.insert(id, topic);
        if is_auto_task {
            self.running_auto.insert(id);
        }
        Ok(Step::Launched)
    }
}

enum Step {
    Launched,
    Empty,
    Rescan,
}

pub(super) async fn dispatch(job: jobs::Run, maintenance: bool) -> Result<Option<Instant>> {
    let driver = Driver::new(job).await?;
    let supervisor = &driver.engine.supervisor;
    let slots = if maintenance {
        &supervisor.maintenance_slots
    } else {
        &supervisor.chat_slots
    };
    let mut queue = Queue::default();
    let revoked = driver.store.revoked();
    let topic = if maintenance { MAINTAIN } else { DISPATCH };
    while !driver.stop.is_cancelled() {
        if revoked.is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        if slots.is_closed() || supervisor.reaper.stopping() {
            return Err(CoreError::Busy);
        }
        while let Some(joined) = queue.active.try_join_next_with_id() {
            queue.finished(joined)?;
        }
        if let Some(retry) = &queue.database
            && retry.at > Instant::now()
        {
            // No notice or unrelated completion can bypass a store outage.
            tokio::select! {
                () = driver.stop.cancelled() => break,
                () = revoked.cancelled() => return Err(CoreError::StaleFence),
                Some(joined) = queue.active.join_next_with_id() => queue.finished(joined)?,
                () = sleep_until(retry.at) => (),
            }
            continue;
        }
        // Preparation and admission have independent limits. Only an empty
        // scan needs a database notification or timer.
        let mut notices = driver.store.subscribe_topics();
        match queue.launch(&driver, maintenance).await {
            Err(CoreError::Busy) if driver.stop.is_cancelled() => break,
            Ok(Step::Launched | Step::Rescan) => continue,
            Ok(Step::Empty) => (),
            Err(e) => {
                queue.unavailable_at(DispatchStage::Scan, e)?;
                continue;
            }
        }
        if queue.active.is_empty() && queue.retries.is_empty() {
            return Ok(Some(
                Instant::now() + if maintenance { MAX_DELAY } else { RECHECK },
            ));
        }
        let mut wake = Instant::now() + RECHECK;
        for (key, retry) in &queue.retries {
            if !queue.running.values().any(|k| k == key) {
                wake = wake.min(retry.at);
            }
        }
        tokio::select! {
            () = driver.stop.cancelled() => break,
            () = revoked.cancelled() => return Err(CoreError::StaleFence),
            Some(joined) = queue.active.join_next_with_id() => queue.finished(joined)?,
            signal = async {
                loop {
                    match notices.recv().await {
                        Ok(n) if n.wid == driver.ctx.wid() && n.topic == topic => break,
                        Ok(_) => continue,
                        Err(RecvError::Lagged(_)) => break,
                        Err(RecvError::Closed) => return Err(CoreError::StaleFence),
                    }
                }
                Ok(())
            } => signal?,
            () = sleep_until(wake) => (),
        }
    }
    while queue.active.join_next().await.is_some() {}
    Ok(None)
}
