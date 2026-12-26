use super::*;
use core_store::domains::finance::PendingEffect;

pub(super) const REVIEW: &str = "通道归属或版本与移交目标不符，请核对当前归属后再处理";
const WAIT: Duration = Duration::from_secs(5);

enum Resolution {
    Confirmed(ChannelOutcome, Value),
    Review(i64),
}

fn mismatch(actual: &Value, app: &str, expected: i64) -> Result<Resolution> {
    let owner = s(&actual["owner"]);
    if matches!(owner, "core" | "stock" | "paused")
        && owned_by(actual, app, owner)
        && let Some(version) = number(&actual["version"]).filter(|v| *v > expected)
    {
        return Ok(Resolution::Review(version));
    }
    // An untrusted snapshot or one at the original version is insufficient
    // evidence to stop recovery.
    Err(error(409, REVIEW))
}

pub(super) fn version(p: &PendingEffect, app: &str) -> Result<i64> {
    p.operation
        .strip_prefix(&format!("channel:{app}:"))
        .and_then(|suffix| suffix.split_once(':'))
        .filter(|(_, target)| matches!(*target, "core" | "stock" | "paused"))
        .and_then(|(version, _)| version.parse().ok())
        .filter(|version| (0..=MAX).contains(version))
        .ok_or(CoreError::Invalid)
}

pub(super) struct Channel<'a> {
    pub db: &'a PgStore,
    pub ctx: &'a WorkspaceContext,
    pub fence: &'a WriteFence,
    pub port: &'a dyn Managed,
    pub app: &'a str,
}

impl Channel<'_> {
    pub async fn record(&self, result: TransferResult<'_>) -> Result<()> {
        self.db.register_result(self.ctx, self.fence, &result).await
    }

    // Persist the resume obligation before starting the receiver. A crash
    // before the final receipt can repeat resume, never the original move.
    pub async fn finish(
        &self,
        p: &PendingEffect,
        outcome: ChannelOutcome,
        resume: bool,
    ) -> Result<()> {
        if resume {
            if p.resume.is_none() || p.review_version.is_some() {
                self.record(TransferResult::NeedResume(p, outcome)).await?;
            }
            if !matches!(timeout(WAIT, self.port.resume(self.app)).await, Ok(Ok(()))) {
                self.record(TransferResult::Deferred(p)).await?;
                return Err(CoreError::Busy);
            }
        }
        self.record(TransferResult::Settled(p, outcome)).await
    }

    async fn ownership(&self) -> Result<Value> {
        timeout(WAIT, self.port.ownership(self.app))
            .await
            .map_err(|_| CoreError::Timeout)?
    }

    async fn resolve(&self, p: &PendingEffect, current: Option<&Value>) -> Result<Resolution> {
        let app = self.app;
        let expected = version(p, app)?;
        if let Some(reason) = p.resume {
            let actual = match current {
                Some(v) => v.clone(),
                None => match self.ownership().await {
                    Ok(v) => v,
                    // A proven unsent action can be undone locally while Stock
                    // is out of reach. If it answers, it decides: somebody else
                    // may have taken the channel since, and only one side may
                    // receive.
                    Err(e)
                        if reason == ChannelOutcome::Unsent
                            && (e == CoreError::Timeout || is_unsent(&e)) =>
                    {
                        return Ok(Resolution::Confirmed(reason, Value::Null));
                    }
                    Err(e) => return Err(e),
                },
            };
            if !owned_by(&actual, app, "core") {
                return mismatch(&actual, app, expected);
            }
            return Ok(Resolution::Confirmed(reason, actual));
        }
        if let Some(v) = current {
            if observed(v, app, &p.operation) {
                return Ok(Resolution::Confirmed(ChannelOutcome::Applied, v.clone()));
            }
            if let Ok(review) = mismatch(v, app, expected) {
                return Ok(review);
            }
        }

        // Pre-migration records lack the old owner. Only a snapshot of the
        // original version can supply it, and still requires the same CAS.
        let legacy;
        let previous = if let Some(owner) = &p.previous_owner {
            owner.as_str()
        } else {
            legacy = match current {
                Some(v) => v.clone(),
                None => self.ownership().await?,
            };
            if observed(&legacy, app, &p.operation) {
                return Ok(Resolution::Confirmed(ChannelOutcome::Applied, legacy));
            }
            let owner = s(&legacy["owner"]);
            if !matches!(owner, "core" | "stock" | "paused")
                || !owned_by(&legacy, app, owner)
                || legacy["version"] != expected
            {
                return mismatch(&legacy, app, expected);
            }
            owner
        };

        // Stock atomically advances the version even for a same-owner CAS.
        // Only its success excludes a delayed original request. A timeout,
        // or refusal while the old receiver is stopping, proves nothing.
        let barrier = timeout(WAIT, self.port.transfer(app, expected, previous)).await;
        match barrier {
            Ok(Ok(v)) if owned_by(&v, app, previous) && v["version"] == expected + 1 => {
                Ok(Resolution::Confirmed(ChannelOutcome::NotApplied, v))
            }
            // Stock reads the current state after committing its CAS. An
            // intervening change can already be visible in that response.
            Ok(Ok(v)) => mismatch(&v, app, expected),
            Ok(Err(
                CoreError::Identity {
                    status: 409,
                    code: Some(VERSION_CONFLICT),
                    ..
                }
                | CoreError::Legacy {
                    status: 409,
                    code: Some(VERSION_CONFLICT),
                    ..
                },
            )) => {
                let actual = self.ownership().await?;
                if observed(&actual, app, &p.operation) {
                    Ok(Resolution::Confirmed(ChannelOutcome::Applied, actual))
                } else {
                    mismatch(&actual, app, expected)
                }
            }
            _ => Err(CoreError::Busy),
        }
    }

    pub async fn reconcile(
        &self,
        p: &PendingEffect,
        current: Option<&Value>,
    ) -> Result<(ChannelOutcome, Value)> {
        if !p.unknown || p.review_version.is_some() {
            return Err(CoreError::Conflict);
        }
        let (outcome, actual) = match self.resolve(p, current).await {
            Ok(Resolution::Confirmed(outcome, actual)) => (outcome, actual),
            Ok(Resolution::Review(version)) => {
                self.record(TransferResult::Review(p, version)).await?;
                return Err(error(409, REVIEW));
            }
            Err(e) => {
                self.record(TransferResult::Deferred(p)).await?;
                return Err(e);
            }
        };
        self.finish(p, outcome, p.resume.is_some() || actual["owner"] == "core")
            .await?;
        Ok((outcome, actual))
    }
}

pub(super) async fn check(w: &Work<'_>) -> Result<()> {
    let Some(app) = w.api.stock.managed.as_deref() else {
        return Ok(());
    };
    let Ok(_guard) = w.api.channel.try_lock() else {
        return Ok(());
    };
    let pending =
        w.db.read(w.ctx)
            .await?
            .finance_pending(&format!("channel:{app}"))
            .await?;
    if let Some(p) = pending
        && p.unknown
        && p.due
    {
        Channel {
            db: w.db,
            ctx: w.ctx,
            fence: w.fence,
            port: w.api.managed.as_ref(),
            app,
        }
        .reconcile(&p, None)
        .await?;
    }
    Ok(())
}
