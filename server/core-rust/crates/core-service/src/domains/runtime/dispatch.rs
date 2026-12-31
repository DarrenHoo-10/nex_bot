use super::*;
use core_store::domains::runtime::{RuntimeWatch, bridge::PromptCache};
use futures_util::FutureExt;
use tokio::{
    sync::broadcast::error::RecvError,
    task::{Id, JoinError},
    time::sleep_until,
};

mod admission;
#[cfg(test)]
mod tests;

const RECHECK: Duration = Duration::from_secs(2);
const MAX_DELAY: Duration = Duration::from_secs(30);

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
    Topic(CoreError),
    Store(CoreError),
}

// A queue already excludes its in-flight conversations. Bound the number
// preparing or waiting for admission separately from real runner resources.
struct RecallPool {
    preparing: Arc<tokio::sync::Semaphore>,
    recent: std::sync::Mutex<HashMap<String, (Instant, Vec<String>)>>,
}
impl Default for RecallPool {
    fn default() -> Self {
        Self {
            preparing: Arc::new(tokio::sync::Semaphore::new(4)),
            recent: Default::default(),
        }
    }
}
impl RecallPool {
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

    fn warn(&mut self, error: &CoreError) {
        let now = Instant::now();
        if self.warn_after.is_none_or(|at| at <= now) {
            let class = match error {
                CoreError::Busy => "busy",
                CoreError::Timeout => "timeout",
                CoreError::Conflict => "conflict",
                CoreError::UnknownEffect => "unknown effect",
                _ => "other",
            };
            eprintln!("WARN: runtime dispatch attempt failed ({class})");
            self.warn_after = Some(now + MAX_DELAY);
        }
    }

    fn unavailable(&mut self, error: CoreError) -> Result<()> {
        if matches!(
            error,
            CoreError::StaleFence | CoreError::Unauthorized | CoreError::Forbidden
        ) || self.active.is_empty() && self.retries.is_empty()
        {
            // With no work to drain the job controller owns store retries.
            return Err(error);
        }
        self.warn(&error);
        self.database = Some(Retry::after(self.database.as_ref()));
        Ok(())
    }

    fn finished(&mut self, joined: std::result::Result<(Id, Completion), JoinError>) -> Result<()> {
        let (id, result) =
            joined.unwrap_or_else(|e| (e.id(), Completion::Topic(CoreError::Internal)));
        let topic = self.running.remove(&id).ok_or(CoreError::Internal)?;
        match result {
            Completion::Store(error) => return self.unavailable(error),
            Completion::Topic(error) => {
                self.warn(&error);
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

    async fn launch(&mut self, driver: &Driver, maintenance: bool) -> Result<Step> {
        let revoked = driver.store.revoked();
        let mut watch = RuntimeWatch::new(driver.ctx.wid());
        let scan = Instant::now();
        let excluded = self.excluded(scan);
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
            let candidate = read.due_run(maintenance, &excluded).await?;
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
        let pool = self.recall.clone();
        let speculative = !maintenance && driver.memory.is_some() && driver.vault.is_some();
        let (ticket, read, permit) = if speculative {
            let Ok(permit) = pool.preparing.clone().try_acquire_owned() else {
                drop(read);
                // Never keep a read snapshot waiting behind other lookups.
                tokio::select! {
                    biased;
                    () = revoked.cancelled()=>return Err(CoreError::StaleFence),
                    () = driver.stop.cancelled()=>(),
                    Some(joined) = self.active.join_next_with_id()=> self.finished(joined)?,
                    _ = pool.preparing.acquire()=>(),
                }
                return Ok(Step::Rescan);
            };
            (None, Some(read), Some(permit))
        } else {
            let waiting = driver.engine.supervisor.reserve(mode);
            tokio::pin!(waiting);
            if let Some(result) = waiting.as_mut().now_or_never() {
                (Some(result?), Some(read), None)
            } else {
                drop(read);
                let Some(ticket) = self
                    .wait_for_slot(waiting, &mut watch, &driver.stop, &revoked)
                    .await?
                else {
                    return Ok(Step::Rescan);
                };
                (Some(ticket), None, None)
            }
        };
        let topic = candidate.conversation().to_owned();
        let lane = driver.clone();
        let work = async move {
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            if !maintenance && let Some(vault) = &lane.vault {
                // Speculation cannot fail a task or bypass the normal denial/defer path.
                let mut read = match read {
                    Some(read) => read,
                    None => match lane.store.read(&lane.ctx).await {
                        Ok(read) => read,
                        Err(e) => return Completion::Store(e),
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
            } else {
                drop(read);
            }
            // No network lookup or read transaction after runner admission.
            let ticket = match ticket {
                Some(ticket) => ticket,
                None => tokio::select! {
                    biased;
                    ()=lane.stop.cancelled()=>return Completion::Done,
                    ()=revoked.cancelled()=>return Completion::Done,
                    ()=watch.changed()=>return Completion::Done,
                    result=lane.engine.supervisor.reserve(mode)=> match result {
                        Ok(ticket)=>ticket,
                        Err(e)=>return Completion::Store(e),
                    }
                },
            };
            drop(permit);
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            let scope = lane.scope().await;
            let mut tx = match lane.store.write(&lane.ctx, &lane.fence).await {
                Ok(tx) => tx,
                Err(e) => return Completion::Store(e),
            };
            let claim = match tx.claim_candidate(candidate, &*lane.engine.ports).await {
                Ok(claim) => claim,
                Err(CoreError::StaleFence) => return Completion::Store(CoreError::StaleFence),
                Err(e) => return Completion::Topic(e),
            };
            if lane.stop.is_cancelled() || revoked.is_cancelled() {
                return Completion::Done;
            }
            // Register before COMMIT can yield or lose its reply. A rollback
            // leaves no matching lease and the completion job is a no-op.
            let claim = match claim {
                Some((run, plan)) => match scope.claiming(run) {
                    Ok(worker) => Some((worker, plan)),
                    Err(e) => return Completion::Topic(e),
                },
                None => None,
            };
            if let Err(e) = tx.commit().await {
                return match e {
                    CoreError::StaleFence | CoreError::Forbidden | CoreError::Unauthorized => {
                        Completion::Store(e)
                    }
                    _ => Completion::Topic(e),
                };
            }
            let Some((worker, plan)) = claim else {
                return Completion::Skipped;
            };
            match lane.work_registered(worker, plan, ticket).await {
                Ok(()) => Completion::Done,
                Err(CoreError::StaleFence) => Completion::Store(CoreError::StaleFence),
                Err(e) => Completion::Topic(e),
            }
        };
        let handle = self.active.spawn(PromptCache::scope(work));
        self.running.insert(handle.id(), topic);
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
                queue.unavailable(e)?;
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
