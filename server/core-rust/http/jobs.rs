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
    start_jobs(state, context, jobs.iter())
}

fn start_jobs(
    state: &AppState,
    context: &WorkspaceContext,
    jobs: impl Iterator<Item = &'static Job>,
) -> Result<JoinSet<Result<()>>> {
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
    let mut set = JoinSet::new();
    for job in jobs {
        set.spawn(supervise(state.clone(), context.clone(), job));
    }
    Ok(set)
}
/// Only the composition root supplies this verified local job identity.
/// It must never be taken from a current HTTP request.
pub struct Authorization(pub WorkspaceContext);

pub(crate) async fn run_registered(
    state: &AppState,
    registry: &'static [&'static [Job]],
    server: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<()> {
    use std::io;
    if registry.iter().all(|jobs| jobs.is_empty()) {
        return server.await;
    }
    let auth = state
        .service::<Authorization>()
        .map_err(|_| io::Error::other("missing job authorization"))?;
    if !matches!(auth.0.principal(), core_domain::access::Principal::Job(_)) {
        return Err(io::Error::other("invalid job principal"));
    }
    let mut set = start_jobs(
        state,
        &auth.0,
        registry.iter().flat_map(|group| group.iter()),
    )
    .map_err(|_| io::Error::other("invalid job registration"))?;
    tokio::pin!(server);
    let result = tokio::select! {
        done=&mut server=>done,
        result=set.join_next()=>{
            let expected=state.shutdown.is_cancelled() && matches!(result,Some(Ok(Ok(()))));
            state.shutdown.cancel();
            server.await?;
            if expected {Ok(())} else {Err(io::Error::other("background job stopped"))}
        }
    };
    state.shutdown.cancel();
    let drain = async {
        while let Some(job) = set.join_next().await {
            if !matches!(job, Ok(Ok(()))) {
                return Err(io::Error::other("background job failed"));
            }
        }
        Ok(())
    };
    match timeout(super::DRAIN_TIMEOUT, drain).await {
        Ok(status) => status?,
        Err(_) => eprintln!("WARN: job drain timed out"),
    }
    result
}

async fn supervise(state: AppState, context: WorkspaceContext, job: &'static Job) -> Result<()> {
    let store = state.store()?;
    let revoked = store.revoked();
    let call = Call {
        deadline: Instant::now() + Duration::from_secs(2),
        cancel: state.shutdown.child_token(),
    };
    let fence = context.claim(store, &call).await?;
    let stop = state.shutdown.child_token();
    let _cancel = stop.clone().drop_guard();
    let mut recover = true;
    loop {
        store.validate(&context, &fence).await?;
        if revoked.is_cancelled() || state.shutdown.is_cancelled() {
            return Ok(());
        }
        let phase = if recover { Phase::Recover } else { Phase::Tick };
        let mut work = (job.run)(Run {
            state: state.clone(),
            context: context.clone(),
            fence: fence.clone(),
            stop: stop.clone(),
            phase,
        });
        let ownership = async {
            loop {
                sleep(Duration::from_secs(1)).await;
                timeout(Duration::from_secs(2), store.validate(&context, &fence))
                    .await
                    .map_err(|_| CoreError::StaleFence)??;
            }
        };
        tokio::pin!(ownership);
        let next = tokio::select! {
            biased;
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            result=&mut ownership=>return result,
            ()=state.shutdown.cancelled()=>{
                stop.cancel();
                if let Stop::Drain(limit)=job.stop {
                    tokio::select!{
                        ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
                        result=&mut ownership=>return result,
                        r=timeout(limit,work)=>{r.map_err(|_|CoreError::Timeout)??;}
                    }
                }
                return Ok(());
            }
            result=&mut work=>result?,
        };
        if recover {
            recover = false;
            continue;
        }
        let due = match job.schedule {
            Schedule::Every(period) => Instant::now() + period,
            Schedule::Due => next.ok_or(CoreError::Invalid)?,
        };
        tokio::select! {
            ()=revoked.cancelled()=>return Err(CoreError::StaleFence),
            result=&mut ownership=>return result,
            ()=state.shutdown.cancelled()=>return Ok(()),
            ()=tokio::time::sleep_until(due)=>{}
        }
    }
}
