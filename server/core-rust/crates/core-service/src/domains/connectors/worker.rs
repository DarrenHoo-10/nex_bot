use super::*;
use core_store::domains::connectors::ConnectorResult;
use futures_util::{StreamExt, stream};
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
                let more = tx.connector_tick(&port.services(&key)).await?;
                let delay = if more {
                    1
                } else {
                    tx.next_connector_tick().await?
                };
                tx.commit_workflow_batch(&run.stop).await?;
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
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.lock_workflow().await?;
                tx.recover_effects().await?;
                if run.stop.is_cancelled() {
                    return Ok(None);
                }
                let tasks = tx.claim_due(WORK, 4).await?;
                let full = tasks.len() == 4;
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
    sent: std::sync::atomic::AtomicBool,
}
impl Checked<'_> {
    async fn validate(&self) -> Result<()> {
        // Stay inside dispatch's overall deadline. In a multi-step exchange
        // retry only this read, never a token request that already went out.
        loop {
            if self.run.stop.is_cancelled() {
                return Err(CoreError::Busy);
            }
            match self.check().await {
                Ok(()) if self.run.stop.is_cancelled() => return Err(CoreError::Busy),
                Err(CoreError::Busy) => sleep(Duration::from_millis(100)).await,
                Err(CoreError::Unauthorized) => return Err(CoreError::Forbidden),
                other => return other,
            }
        }
    }
    async fn check(&self) -> Result<()> {
        let store = self.run.state.store()?;
        store.validate(&self.run.context, &self.run.fence).await?;
        let mut tx = store.read(&self.run.context).await?;
        if !tx
            .connector_live(&self.port.services(self.key), self.attempt)
            .await?
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
impl Transport for Checked<'_> {
    fn request<'a>(&'a self, req: provider::Request) -> Pending<'a, provider::Reply> {
        Box::pin(async move {
            self.validate().await?;
            let limit = req.limit;
            self.sent.store(true, std::sync::atomic::Ordering::Relaxed);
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
        credentials: provider::McpCredentials<'a>,
        pinned: Vec<std::net::IpAddr>,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            self.validate().await?;
            self.sent.store(true, std::sync::atomic::Ordering::Relaxed);
            self.port
                .transport
                .mcp(url, transport, credentials, pinned)
                .await
        })
    }
}
async fn dispatch(run: &jobs::Run, a: Attempt) -> Result<()> {
    if run.stop.is_cancelled() {
        // Still claimed, so the next boot can safely return it to ready.
        return Ok(());
    }
    let store = run.state.store()?;
    let port = run.state.service::<Connectors>()?;
    let key = run.state.service::<VaultKey>()?;
    let svc = port.services(&key);
    let mut tx = store.write(&run.context, &run.fence).await?;
    if run.stop.is_cancelled() {
        return Ok(());
    }
    let task = tx.start_connector(&svc, &a).await?;
    tx.commit().await?;
    let Some(task) = task else { return Ok(()) };
    let guarded = Checked {
        run,
        port: &port,
        key: &key,
        attempt: &a,
        sent: false.into(),
    };
    let secs = match task.operation.as_str() {
        "revoke" => 10,
        "device_begin" => 15,
        "test" if task.provider == "mcp" => 15,
        _ => 45,
    };
    // The supervisor drops this future at DRAIN_TIMEOUT. Lease renewal also
    // stops at shutdown. Allow an in-flight reply one third of the window,
    // leaving the registration budget (5s) and one renewal interval (5s).
    let draining = async {
        run.stop.cancelled().await;
        if guarded.sent.load(std::sync::atomic::Ordering::Relaxed) {
            sleep(crate::http::DRAIN_TIMEOUT / 3).await;
        }
    };
    let answer = tokio::select! {
        biased;
        () = draining => provider::Completion::Busy,
        result = timeout(Duration::from_secs(secs), provider::execute(&guarded, svc.config, &task)) =>
            result.unwrap_or(provider::Completion::Busy),
    };
    let answer = if matches!(answer, provider::Completion::Busy)
        && guarded.sent.load(std::sync::atomic::Ordering::Relaxed)
    {
        provider::Completion::Unknown
    } else {
        answer
    };
    if matches!(answer, provider::Completion::Busy) {
        let mut tx = store.write(&run.context, &run.fence).await?;
        tx.defer_unsent_connector(&svc, &a).await?;
        return tx.commit().await.map(|_| ());
    }
    let record = ConnectorResult {
        svc: &svc,
        attempt: &a,
        reply: &answer,
    };
    store
        .register_result(&run.context, &run.fence, &record)
        .await
}
