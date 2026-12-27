use super::*;
use core_store::domains::devices::DirectoryObservation;

pub(super) const JOB: jobs::Job = jobs::Job {
    name: "devices.directory",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    run: |run| {
        Box::pin(async move {
            let g = run.state.service::<Gateway>()?;
            let call = Call {
                cancel: run.stop,
                deadline: Instant::now() + Duration::from_secs(5),
            };
            let r = Request {
                app: &run.state,
                ctx: &run.context,
                fence: &run.fence,
                call: &call,
                g: &g,
            };
            let more = r.send_directory(None).await?;
            if call.check().is_ok() {
                r.probe_directory().await?;
            }
            Ok(Some(
                Instant::now()
                    + if more {
                        Duration::from_millis(100)
                    } else {
                        Duration::from_secs(3)
                    },
            ))
        })
    },
};

impl Request<'_> {
    pub(super) async fn sync_now(&self, device: &str) {
        // The HTTP reply carries a once-only ticket. After commit, a slow
        // directory must not turn that successful claim into a failed request.
        let until = self
            .call
            .deadline
            .min(Instant::now() + Duration::from_secs(1));
        let _ = timeout_at(until, self.send_directory(Some(device))).await;
    }
    async fn send_directory(&self, device: Option<&str>) -> Result<bool> {
        self.g.ports.auxiliary.available()?;
        let mut tx = self.write().await?;
        let Some((attempt, op)) = tx.take_directory(device).await? else {
            return Ok(false);
        };
        tx.commit().await?;
        self.check_before_send(&attempt).await?;
        let result = timeout_at(
            self.call.deadline,
            self.g
                .ports
                .auxiliary
                .perform(self.ctx, attempt.key.as_str(), op, self.call),
        )
        .await;
        let receipt = if matches!(result, Ok(Ok(_))) {
            OutboxResult::Sent(&attempt, "directory")
        } else {
            OutboxResult::Unknown(&attempt)
        };
        self.app
            .store()?
            .register_result(self.ctx, self.fence, &receipt)
            .await?;
        Ok(true)
    }
    pub(super) async fn probe_directory(&self) -> Result<()> {
        self.g.ports.auxiliary.available()?;
        // Independent keyset scan. An unavailable receipt cannot starve
        // later probes or ordinary registrations.
        let cursor = self
            .g
            .directory_cursor
            .lock()
            .map_err(|_| CoreError::Internal)?
            .clone();
        let next = self
            .app
            .store()?
            .read(self.ctx)
            .await?
            .next_directory_probe(&cursor, self.fence.owner_boot())
            .await?;
        *self
            .g
            .directory_cursor
            .lock()
            .map_err(|_| CoreError::Internal)? = next
            .as_ref()
            .map_or_else(String::new, |(k, _)| k.as_str().into());
        let Some((key, attempt)) = next else {
            return Ok(());
        };
        self.app.store()?.validate(self.ctx, self.fence).await?;
        self.call.check()?;
        let Ok(Ok(applied)) = timeout_at(
            self.call.deadline,
            self.g
                .ports
                .auxiliary
                .directory_applied(self.ctx, key.as_str(), self.call),
        )
        .await
        else {
            let mut tx = self.app.store()?.write(self.ctx, self.fence).await?;
            tx.defer_directory_probe(&key, attempt).await?;
            tx.commit().await?;
            return Ok(());
        };
        self.app
            .store()?
            .register_result(
                self.ctx,
                self.fence,
                &DirectoryObservation {
                    key: &key,
                    attempt,
                    applied,
                },
            )
            .await
    }
}
