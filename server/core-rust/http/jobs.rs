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
    let mut set = JoinSet::new();
    for job in jobs {
        if job.owner != crate::OWNER
            || job.name.is_empty()
            || matches!(job.schedule,Schedule::Every(d) if d.is_zero())
        {
            return Err(CoreError::Invalid);
        }
        set.spawn(supervise(state.clone(), context.clone(), job));
    }
    Ok(set)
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
