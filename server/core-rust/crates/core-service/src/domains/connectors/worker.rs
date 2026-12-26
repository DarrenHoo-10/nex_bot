use super::*;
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
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                tx.recover_effects().await?;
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
}
impl Checked<'_> {
    async fn validate(&self) -> Result<()> {
        let mut tx = self
            .run
            .state
            .store()?
            .write(&self.run.context, &self.run.fence)
            .await?;
        if !tx
            .connector_live(&self.port.services(self.key), self.attempt)
            .await?
        {
            return Err(CoreError::Forbidden);
        }
        tx.commit().await?;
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
async fn dispatch(run: &jobs::Run, a: Attempt) -> Result<()> {
    let store = run.state.store()?;
    let port = run.state.service::<Connectors>()?;
    let key = run.state.service::<VaultKey>()?;
    let svc = port.services(&key);
    let mut tx = store.write(&run.context, &run.fence).await?;
    let task = tx.start_connector(&svc, &a).await?;
    tx.commit().await?;
    let Some(task) = task else { return Ok(()) };
    let guarded = Checked {
        run,
        port: &port,
        key: &key,
        attempt: &a,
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
    let mut tx = store.write(&run.context, &run.fence).await?;
    tx.settle_connector(&svc, &a, answer).await?;
    tx.commit().await?;
    Ok(())
}
