use super::*;
use core_store::domains::connectors::{ConnectorResult, SENDING};
use futures_util::{StreamExt, stream};
use std::sync::atomic::{AtomicBool, Ordering};
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: TICK,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        wake_topics: &[TICK],
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<Connectors>()?;
                let key = run.state.service::<VaultKey>()?;
                let (batch, delay) = run
                    .state
                    .store()?
                    .connector_tick(&run.context, &run.fence, &port.services(&key), &run.stop)
                    .await?;
                Ok(crate::domains::routines::next_batch(batch, Duration::from_millis(delay)).await)
            })
        },
    },
    jobs::Job {
        name: WORK,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::LongDue,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        wake_topics: &[WORK, core_store::postgres::topics::OUTBOX],
        run: |run| {
            Box::pin(async move {
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let store = run.state.store()?;
                let (tasks, full) = {
                    let _permit =
                        jobs::acquire_db_permit(&run.state, WORK, &store.revoked()).await?;
                    if run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    let mut tx = store.write(&run.context, &run.fence).await?;
                    tx.recover_effects().await?;
                    if run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    let tasks = tx.claim_due(WORK, 4).await?;
                    let full = tasks.len() == 4;
                    if run.stop.is_cancelled() {
                        return Ok(None);
                    }
                    tx.commit().await?;
                    (tasks, full)
                };
                let results = stream::iter(tasks)
                    .map(|a| dispatch(&run, a))
                    .buffer_unordered(4)
                    .collect::<Vec<_>>()
                    .await;
                for r in results {
                    r?
                }
                Ok(Some(
                    Instant::now() + Duration::from_millis(if full { 1 } else { 5000 }),
                ))
            })
        },
    },
];
/// The longest request, and the retry budget of `register_result`.
const REQUEST: Duration = Duration::from_secs(45);
const REGISTER: Duration = Duration::from_secs(5);
/// What a session recheck may still take once shutdown has begun.
const LAST_CHECK: Duration = Duration::from_secs(2);
// Recovery turns an expired attempt into an unknown one. It must never
// overtake a worker that is still confirming or saving the reply.
const _: () =
    assert!(REQUEST.as_secs() + RECHECK.as_secs() + REGISTER.as_secs() + 10 <= SENDING.as_secs());
const _: () = assert!(
    crate::http::DRAIN_TIMEOUT.as_secs() / 3 + LAST_CHECK.as_secs() + REGISTER.as_secs()
        < crate::http::DRAIN_TIMEOUT.as_secs()
);
struct Checked<'a> {
    run: &'a jobs::Run,
    port: &'a Connectors,
    key: &'a VaultKey,
    attempt: &'a Attempt,
    verified: &'a SessionVerification,
    sent: AtomicBool,
}
impl Checked<'_> {
    async fn validate(&self) -> Result<()> {
        if self.run.stop.is_cancelled() {
            return Err(CoreError::Busy);
        }
        // The first request follows dispatch's preflight. Each additional
        // request must recheck G before opening the next local snapshot.
        let mut verified = self.verified.clone();
        if self.sent.load(Ordering::SeqCst) {
            recheck(&mut verified, &self.run.context, &*self.port.port)
                .await
                .map_err(|_| CoreError::UnknownEffect)?;
        }
        // Stay inside dispatch's overall deadline. In a multi-step exchange
        // retry only this read, never a token request that already went out.
        loop {
            if self.run.stop.is_cancelled() {
                return Err(CoreError::Busy);
            }
            match self.check(&verified).await {
                Ok(()) if self.run.stop.is_cancelled() => return Err(CoreError::Busy),
                Err(CoreError::Busy | CoreError::Timeout) => {
                    sleep(Duration::from_millis(100)).await
                }
                Err(CoreError::Unauthorized) => return Err(CoreError::Forbidden),
                other => return other,
            }
        }
    }
    async fn check(&self, verified: &SessionVerification) -> Result<()> {
        let store = self.run.state.store()?;
        store.validate(&self.run.context, &self.run.fence).await?;
        let mut tx = store.read(&self.run.context).await?;
        if !tx
            .connector_live(&self.port.services(self.key), verified, self.attempt)
            .await?
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
impl provider::McpCheck for Checked<'_> {
    fn before_send(&self) -> Pending<'_, ()> {
        Box::pin(async move {
            self.validate().await?;
            self.sent.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}
impl Transport for Checked<'_> {
    fn request<'a>(&'a self, req: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            self.validate().await?;
            let limit = req.limit;
            let read_only = req.method == "GET";
            self.sent.store(true, Ordering::SeqCst);
            let reply = self.port.transport.request(req).await?;
            if reply.body.to_string().len() > limit {
                return Err(if read_only {
                    CoreError::TooLarge
                } else {
                    CoreError::UnknownEffect
                });
            }
            Ok(reply)
        })
    }
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async move {
            self.validate().await?;
            self.port.transport.resolve(host).await
        })
    }
    fn mcp<'a>(
        &'a self,
        url: &'a str,
        transport: &'a str,
        credentials: provider::McpCredentials<'a>,
        pinned: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            let value = self
                .port
                .transport
                .mcp(url, transport, credentials.with_check(self), pinned)
                .await?;
            if !self.sent.load(Ordering::SeqCst) {
                return Err(CoreError::Internal);
            }
            Ok(value)
        })
    }
}
async fn defer(run: &jobs::Run, a: &Attempt) -> Result<()> {
    let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
    tx.defer_unsent_connector(a).await?;
    tx.commit().await?;
    Ok(())
}
async fn dispatch(run: &jobs::Run, a: Attempt) -> Result<()> {
    let store = run.state.store()?;
    let port = run.state.service::<Connectors>()?;
    let key = run.state.service::<VaultKey>()?;
    let svc = port.services(&key);
    if run.stop.is_cancelled() {
        return defer(run, &a).await;
    }
    let mut verified = store
        .read(&run.context)
        .await?
        .connector_work_session(&a)
        .await?;
    let check = tokio::select! {
        _=run.stop.cancelled()=>return defer(run,&a).await,
        result=verified.recheck(&run.context,svc.port)=>result,
    };
    match check {
        Err(CoreError::Busy | CoreError::Timeout) => return defer(run, &a).await,
        other => other?,
    }
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        tx.defer_unsent_connector(&a).await?;
        tx.commit().await?;
        return Ok(());
    }
    let task = tx.start_connector(&svc, &verified, &a).await?;
    tx.commit().await?;
    let Some(task) = task else { return Ok(()) };
    let guarded = Checked {
        run,
        port: &port,
        key: &key,
        attempt: &a,
        verified: &verified,
        sent: AtomicBool::new(false),
    };
    let limit = match task.operation.as_str() {
        "revoke" => Duration::from_secs(10),
        "device_begin" => Duration::from_secs(15),
        "test" if task.provider == "mcp" => Duration::from_secs(15),
        _ => REQUEST,
    };
    // Keep one third of the drain window for the pending reply. Session
    // verification and registration still need up to 2s and 5s respectively.
    let draining = async {
        run.stop.cancelled().await;
        if guarded.sent.load(Ordering::SeqCst) {
            sleep(crate::http::DRAIN_TIMEOUT / 3).await;
        }
    };
    let answer = tokio::select! {
        biased;
        () = draining => provider::Completion::Busy,
        result = timeout(limit, provider::execute(&guarded, svc.config, &task)) =>
            result.unwrap_or(provider::Completion::Busy),
    };
    let answer =
        if matches!(answer, provider::Completion::Busy) && guarded.sent.load(Ordering::SeqCst) {
            provider::Completion::Unknown
        } else {
            answer
        };
    if matches!(answer, provider::Completion::Busy) {
        let mut tx = store.write(&run.context, &run.fence).await?;
        tx.retry_unsent_connector(&svc, &verified, &a).await?;
        return tx.commit().await.map(|_| ());
    }
    // Recheck outside registration. If G is unavailable after a send,
    // never publish the unverified reply or return the attempt to ready.
    let mut answer = answer;
    if guarded.sent.load(Ordering::SeqCst) && !matches!(answer, provider::Completion::Unknown) {
        let mut latest = verified.clone();
        // The provider may have spent a single-use code for this reply. G
        // answers over a socket, so shutdown only shortens the wait.
        let closing = async {
            run.stop.cancelled().await;
            sleep(LAST_CHECK).await;
        };
        let confirmed = tokio::select! {
            biased;
            result = recheck(&mut latest, &run.context, svc.port) => result,
            () = closing => Err(CoreError::Busy),
        };
        match confirmed {
            Ok(()) => verified = latest,
            Err(_) => answer = provider::Completion::Unknown,
        }
    }
    let record = ConnectorResult {
        verified: &verified,
        svc: &svc,
        attempt: &a,
        reply: &answer,
    };
    store
        .register_result(&run.context, &run.fence, &record)
        .await
}
