use super::*;
use futures_util::{StreamExt, stream};
use std::sync::atomic::{AtomicBool, Ordering};
pub const JOBS: &[jobs::Job] = &[
    jobs::Job {
        name: TICK,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Cancel,
        run: |run| {
            Box::pin(async move {
                let port = run.state.service::<Connectors>()?;
                let key = run.state.service::<VaultKey>()?;
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.connector_tick(&port.services(&key)).await?;
                let delay = tx.next_connector_tick().await?;
                tx.commit().await?;
                Ok(Some(Instant::now() + Duration::from_millis(delay)))
            })
        },
    },
    jobs::Job {
        name: WORK,
        owner: jobs::Owner::Workspace,
        schedule: jobs::Schedule::Due,
        stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
        run: |run| {
            Box::pin(async move {
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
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
struct Checked<'a> {
    run: &'a jobs::Run,
    port: &'a Connectors,
    key: &'a VaultKey,
    attempt: &'a Attempt,
    verified: &'a SessionVerification,
    sent: AtomicBool,
    checking: AtomicBool,
}
impl Checked<'_> {
    async fn validate(&self) -> Result<()> {
        self.checking.store(true, Ordering::Release);
        let mut verified = self.verified.clone();
        // The first request follows the just-committed preflight. Later
        // requests can follow a slow HTTP call and need a fresh G check.
        if self.sent.load(Ordering::Acquire) {
            recheck(&mut verified, &self.run.context, &*self.port.port)
                .await
                .map_err(|_| CoreError::UnknownEffect)?;
        }
        if self.run.stop.is_cancelled() {
            return Err(CoreError::Timeout);
        }
        let store = self.run.state.store()?;
        store.validate(&self.run.context, &self.run.fence).await?;
        let mut tx = store.read(&self.run.context).await?;
        if !tx
            .connector_live(&self.port.services(self.key), &verified, self.attempt)
            .await?
        {
            self.checking.store(false, Ordering::Release);
            return Err(CoreError::Forbidden);
        }
        drop(tx);
        if self.run.stop.is_cancelled() {
            return Err(CoreError::Timeout);
        }
        self.sent.store(true, Ordering::Release);
        self.checking.store(false, Ordering::Release);
        Ok(())
    }
}
impl Transport for Checked<'_> {
    fn request<'a>(&'a self, req: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            self.validate().await?;
            let limit = req.limit;
            let reply = self.port.transport.request(req).await?;
            if reply.body.to_string().len() > limit {
                return Err(CoreError::TooLarge);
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
        token: &'a str,
        pinned: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.validate().await?;
            self.port.transport.mcp(url, transport, token, pinned).await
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
        checking: AtomicBool::new(false),
    };
    let secs = match task.operation.as_str() {
        "revoke" => 10,
        "device_begin" => 15,
        "test" if task.provider == "mcp" => 15,
        _ => 45,
    };
    let answer = timeout(
        Duration::from_secs(secs),
        provider::execute(&guarded, svc.config, &task),
    )
    .await
    .unwrap_or(provider::Completion::Unknown);
    // A timeout in the guard is not a provider failure. Only a pre-send
    // interruption may return the original claim to the ready queue.
    if guarded.checking.load(Ordering::Acquire) && !guarded.sent.load(Ordering::Acquire) {
        return defer(run, &a).await;
    }
    if guarded.sent.load(Ordering::Acquire) {
        recheck(&mut verified, &run.context, svc.port).await?;
    }
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.settle_connector(&svc, &verified, &a, answer).await?;
    tx.commit().await?;
    Ok(())
}
