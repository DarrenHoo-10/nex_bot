//! Ownership spans the claim commit, initial load, supervisor teardown and the final commit.
//! No negative inference from a missing worker (a claim can precede spawn).
use super::*;
use std::collections::{HashSet, VecDeque};

#[derive(Default)]
pub(super) struct Scope {
    pub(super) ready: OnceCell<()>,
    wake: tokio::sync::Notify,
    // Only synchronous membership changes within one workspace and epoch.
    entries: std::sync::Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    owned: HashSet<(String, i64)>,
    dropped: VecDeque<Exit>,
}

struct Exit {
    run: Run,
    result: Result<Option<RunOutcome>>,
}

pub(super) struct Worker {
    scope: Arc<Scope>,
    exit: Option<Exit>,
}

impl Scope {
    fn entries(&self) -> std::sync::MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn register(self: &Arc<Self>, run: Run) -> Option<Worker> {
        self.entries()
            .owned
            .insert((run.id.clone(), run.generation))
            .then(|| Worker {
                scope: self.clone(),
                exit: Some(Exit {
                    run,
                    result: Err(CoreError::Internal),
                }),
            })
    }

    // A failed COMMIT acknowledgement cannot tell us whether a new
    // lease exists. Only an exact run and generation can be fenced later.
    pub(super) fn claiming(self: &Arc<Self>, run: Run) -> Result<Worker> {
        let mut worker = self.register(run).ok_or(CoreError::Conflict)?;
        worker.exit.as_mut().ok_or(CoreError::Internal)?.result = Err(CoreError::Busy);
        Ok(worker)
    }

    fn take_exit(self: &Arc<Self>) -> Option<Worker> {
        let exit = self.entries().dropped.pop_front()?;
        Some(Worker {
            scope: self.clone(),
            exit: Some(exit),
        })
    }
}

impl Worker {
    fn settled(mut self) {
        if let Some(exit) = self.exit.take() {
            self.scope
                .entries()
                .owned
                .remove(&(exit.run.id, exit.run.generation));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Panic, JoinSet abort, cancellation during commit or database outage.
        // The completion job owns the handoff. Never spawn a detached writer in Drop.
        if let Some(exit) = self.exit.take() {
            self.scope.entries().dropped.push_back(exit);
            self.scope.wake.notify_one();
        }
    }
}

impl Driver {
    pub(super) async fn scope(&self) -> Arc<Scope> {
        let key = (self.ctx.wid(), self.fence.epoch());
        let mut startup = self.engine.recovery.lock().await;
        if let Some(scope) = startup.get(&key) {
            return scope.clone();
        }
        startup.retain(|(wid, epoch), _| *wid != key.0 || *epoch >= key.1);
        startup.entry(key).or_default().clone()
    }

    #[cfg(test)]
    pub(super) async fn work(&self, run: Run, plan: StartRun) -> Result<()> {
        let Some(worker) = self.scope().await.register(run) else {
            return Ok(());
        };
        let ticket = self.engine.supervisor.reserve(plan.mode).await?;
        self.work_registered(worker, plan, ticket).await
    }

    pub(super) async fn work_registered(
        &self,
        mut worker: Worker,
        plan: StartRun,
        ticket: Reservation,
    ) -> Result<()> {
        let exit = worker.exit.as_mut().ok_or(CoreError::Internal)?;
        exit.result = Err(CoreError::Internal);
        let result = self.run_reserved(&exit.run, plan, ticket).await;
        self.finish_worker(worker, result).await
    }

    async fn finish_worker(
        &self,
        mut worker: Worker,
        result: Result<Option<RunOutcome>>,
    ) -> Result<()> {
        if matches!(result, Ok(Some(RunOutcome::Completed))) {
            worker.settled();
            return Ok(());
        }
        let exit = worker.exit.as_mut().ok_or(CoreError::Internal)?;
        exit.result = match result {
            // Keep only content-free classes even during an extended outage.
            Err(CoreError::Forbidden | CoreError::Unauthorized) => {
                Ok(Some(RunOutcome::Recoverable(FailureCode::PermitDenied)))
            }
            Err(CoreError::UnknownEffect) => Ok(Some(RunOutcome::UnknownEffect)),
            Err(CoreError::Timeout) => Ok(Some(RunOutcome::Recoverable(FailureCode::ModelTimeout))),
            Err(e @ (CoreError::Busy | CoreError::ServiceStopping)) => Err(e),
            Err(_) => Err(CoreError::Internal),
            ok => ok,
        };
        // A stale event is not proof the lease changed. The store checks the
        // exact generation again. A lost COMMIT response is safe to retry.
        for delay in [0, 50, 150] {
            if delay != 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            match self.write_exit(exit, false).await {
                Ok(()) => {
                    worker.settled();
                    return Ok(());
                }
                Err(CoreError::Busy | CoreError::Timeout | CoreError::Internal) => (),
                Err(_) => break,
            }
        }
        self.write_exit(exit, true).await?;
        worker.settled();
        Ok(())
    }

    async fn write_exit(&self, exit: &Exit, defer: bool) -> Result<()> {
        let mut tx = self.store.write(&self.ctx, &self.fence).await?;
        if defer {
            tx.defer_run_exit(&exit.run, &exit.result).await?;
        } else {
            tx.settle_run_exit(&exit.run, &exit.result, &*self.engine.ports)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn persist_exits(&self, scope: &Arc<Scope>) -> Result<()> {
        while let Some(worker) = scope.take_exit() {
            self.write_exit(worker.exit.as_ref().ok_or(CoreError::Internal)?, true)
                .await?;
            worker.settled();
        }
        Ok(())
    }
}

// Park without a DB connection or a tick permit. On write failure the
// guard returns to the queue and the job controller supplies backoff.
pub(super) async fn retry_dropped(job: jobs::Run) -> Result<Option<Instant>> {
    let driver = Driver::new(job).await?;
    let scope = driver.scope().await;
    loop {
        driver.persist_exits(&scope).await?;
        scope.wake.notified().await;
    }
}

#[cfg(test)]
mod tests;
