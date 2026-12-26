use super::*;
use core_store::postgres::Decision;

pub(super) const JOB: jobs::Job = jobs::Job {
    name: "devices.directory",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Cancel,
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
        let mut tx = self.app.store()?.write(self.ctx, self.fence).await?;
        let outcome = if matches!(result, Ok(Ok(_))) {
            Outcome::Sent("directory")
        } else {
            Outcome::Unknown
        };
        tx.finish(&attempt, outcome).await?;
        tx.commit().await?;
        Ok(true)
    }
    pub(super) async fn probe_directory(&self) -> Result<()> {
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
            .next_directory_probe(&cursor)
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
        let mut tx = self.write().await?;
        let decision = if applied {
            Decision::ConfirmedSent("directory")
        } else {
            Decision::ConfirmedNotExecuted {
                retry: tx.directory_can_retry(&key, attempt).await?,
            }
        };
        tx.reconcile(&key, attempt, "device-directory", key.as_str(), decision)
            .await?;
        tx.clear_directory_probe(&key, attempt).await?;
        tx.commit().await?;
        Ok(())
    }
}
