use super::*;
use core_store::{
    domains::devices::{DirectoryObservation, PendingPairing},
    postgres::PgStore,
};

/// Call after the issuing transaction commits. Both CLI and D08 wait here.
/// Only the independent directory worker talks to G. No transaction or
/// workflow lock is held across a network call, delay or cancellation.
pub async fn confirmed_pairing(
    store: &PgStore,
    ctx: &WorkspaceContext,
    ticket: PendingPairing,
    call: &Call,
) -> Result<String> {
    let wait = async {
        store.validate(ctx, ticket.fence()).await?;
        let mut delay = Duration::from_millis(25);
        loop {
            call.check()?;
            let ready = {
                let mut tx = store.read(ctx).await?;
                ticket.confirmed(&mut tx).await?
            };
            if ready.is_some() {
                let code = ticket.disclose(store, ctx).await?;
                call.check()?;
                return Ok(code);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_millis(300));
        }
    };
    tokio::select! {
        biased;
        _=call.cancel.cancelled()=>Err(CoreError::Busy),
        result=timeout_at(call.deadline,wait)=>result.map_err(|_|CoreError::Timeout)?,
    }
}

pub(super) const JOB: jobs::Job = jobs::Job {
    name: "devices.directory",
    owner: jobs::Owner::Workspace,
    schedule: jobs::Schedule::Due,
    stop: jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    wake_topics: &["devices.directory", core_store::postgres::topics::OUTBOX],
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
    pub(super) async fn send_directory(&self, device: Option<&str>) -> Result<bool> {
        self.g.ports.auxiliary.available()?;
        let mut tx = self.write().await?;
        let Some((attempt, op)) = tx.take_directory(device).await? else {
            // May have retired a code consumed or expired while queued.
            tx.commit().await?;
            return Ok(false);
        };
        tx.commit().await?;
        self.check_before_send(&attempt).await?;
        let registration = match &op {
            Auxiliary::PairDirectory { registration, .. } => Some(registration.clone()),
            _ => None,
        };
        let result = timeout_at(
            self.call.deadline,
            self.g
                .ports
                .auxiliary
                .perform(self.ctx, attempt.key.as_str(), op, self.call),
        )
        .await;
        let proof = match (&registration, &result) {
            (Some(p), Ok(Ok(v)))
                if p.matches(self.ctx.wid(), attempt.key.as_str(), v) == Some(true) =>
            {
                Some(p.receipt(self.ctx.wid(), attempt.key.as_str(), true))
            }
            (None, Ok(Ok(_))) => Some("directory".to_owned()),
            _ => None,
        };
        let receipt = match &proof {
            Some(v) => OutboxResult::Sent(&attempt, v),
            None => OutboxResult::Unknown(&attempt),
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
        let pair = self
            .app
            .store()?
            .read(self.ctx)
            .await?
            .pair_probe(&key, attempt)
            .await?;
        let probe = async {
            let port = &self.g.ports.auxiliary;
            if let Some(p) = &pair {
                let reply = port
                    .perform(
                        self.ctx,
                        key.as_str(),
                        Auxiliary::PairDirectory {
                            registration: p.clone(),
                            probe: true,
                        },
                        self.call,
                    )
                    .await?;
                p.matches(self.ctx.wid(), key.as_str(), &reply)
                    .ok_or(CoreError::Busy)
            } else {
                port.directory_applied(self.ctx, key.as_str(), self.call)
                    .await
            }
        };
        let Ok(Ok(applied)) = timeout_at(self.call.deadline, probe).await else {
            let mut tx = self.app.store()?.write(self.ctx, self.fence).await?;
            tx.defer_directory_probe(&key, attempt).await?;
            tx.commit().await?;
            return Ok(());
        };
        let receipt = pair.map(|p| p.receipt(self.ctx.wid(), key.as_str(), applied));
        self.app
            .store()?
            .register_result(
                self.ctx,
                self.fence,
                &DirectoryObservation {
                    key: &key,
                    attempt,
                    applied,
                    receipt: receipt.as_deref(),
                },
            )
            .await
    }
}
