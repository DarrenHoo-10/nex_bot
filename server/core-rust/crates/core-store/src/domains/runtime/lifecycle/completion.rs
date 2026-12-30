use super::*;

// Persist only the disposition and, for a transient failure, its original
// retry cutoff. Never retain output, arguments, credentials or an error string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Completion {
    Unstarted,
    DatabaseBusy,
    Shutdown,
    Park,
    Failure(FailureCode),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeferredRetry {
    completion: Completion,
    retry_deadline_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RetryWindow {
    Direct,
    Deferred(i64),
    Closed,
}

impl RetryWindow {
    pub(super) fn open(self, run_deadline: i64, lease_deadline: i64, at: i64) -> bool {
        match self {
            Self::Direct => run_deadline.min(lease_deadline) > at,
            Self::Deferred(deadline) => deadline > at,
            Self::Closed => false,
        }
    }
}

impl Completion {
    pub(super) fn from_exit(exit: &Result<Option<RunOutcome>>) -> Self {
        match exit {
            Ok(None) => Self::Unstarted,
            Ok(Some(RunOutcome::AwaitingApproval)) => Self::Park,
            Ok(Some(RunOutcome::Recoverable(code))) => Self::Failure(*code),
            Ok(Some(RunOutcome::Cancelled)) => Self::Failure(FailureCode::Cancelled),
            Ok(Some(RunOutcome::UnknownEffect)) | Err(CoreError::UnknownEffect) => {
                Self::Failure(FailureCode::UnknownEffect)
            }
            Err(CoreError::Busy) => Self::DatabaseBusy,
            Err(CoreError::ServiceStopping) => Self::Shutdown,
            _ => Self::Failure(FailureCode::Internal),
        }
    }

    pub(super) fn encode(self) -> Result<String> {
        serde_json::to_string(&self).map_err(|_| CoreError::Internal)
    }

    pub(super) fn transient(self) -> bool {
        matches!(self, Self::Failure(code) if code.transient())
    }

    pub(super) fn expired(code: Option<&str>) -> (Self, RetryWindow) {
        let Some(code) = code else {
            return (
                Self::Failure(FailureCode::ModelTimeout),
                RetryWindow::Closed,
            );
        };
        if let Ok(marker) = serde_json::from_str::<DeferredRetry>(code)
            && marker.completion.transient()
        {
            return (
                marker.completion,
                RetryWindow::Deferred(marker.retry_deadline_ms),
            );
        }
        // Older 1040 markers no longer have a provable retry window.
        // Keep their disposition, but never invent a fresh deadline.
        let class = serde_json::from_str(code).unwrap_or(Self::Failure(FailureCode::Internal));
        (class, RetryWindow::Closed)
    }

    pub(super) fn text(self) -> &'static str {
        use FailureCode::*;
        match self {
            Self::DatabaseBusy => "数据存储暂时繁忙，请稍后重试。",
            Self::Shutdown => "服务停止时任务中断，请稍后重试。",
            Self::Failure(PermitDenied) => "执行权限已失效，请检查权限后重试。",
            Self::Failure(
                Internal
                | Disconnected
                | HandshakeTimeout
                | HeartbeatTimeout
                | WriteTimeout
                | ConsumerTimeout
                | UnsupportedVersion
                | UnsupportedCapability
                | InvalidFrame
                | SequenceGap
                | LimitExceeded,
            ) => "任务执行器异常退出，请稍后重试。",
            Self::Failure(code) => failure_text(code),
            _ => "任务未能完成，请稍后重试。",
        }
    }
}

impl PgWrite {
    pub async fn settle_run_exit(
        &mut self,
        run: &Run,
        exit: &Result<Option<RunOutcome>>,
        ports: &Ports,
    ) -> Result<()> {
        if matches!(exit, Ok(Some(RunOutcome::Completed))) {
            return Ok(());
        }
        if matches!(exit, Ok(None)) {
            return self.requeue_unstarted_run(run, ports).await;
        }
        self.interrupt_owned_run(run, Completion::from_exit(exit), RetryWindow::Direct, ports)
            .await
    }

    /// Turn an owned live lease into a fenced local retry. The same UPDATE
    /// stops new model/tool work. This is a no-op after a lost commit ACK,
    /// cancellation, erasure, takeover or replacement of this generation.
    pub async fn defer_run_exit(
        &mut self,
        run: &Run,
        exit: &Result<Option<RunOutcome>>,
    ) -> Result<()> {
        if matches!(exit, Ok(Some(RunOutcome::Completed))) {
            return Ok(());
        }
        let epoch = number(self.fence().epoch())?;
        let Some(through) = self.run_through(run, Some(epoch), false).await? else {
            return Ok(());
        };
        let completion = Completion::from_exit(exit);
        if completion == Completion::Unstarted
            && (through != run.through || !self.withdrawn_before_start(run).await?)
        {
            return Ok(());
        }
        // Both assignments see the old lease. Keep the live fence closed
        // immediately, even if the reaper runs under a different owner.
        let retry_deadline = completion.transient().then_some(run.deadline);
        if exec!(
            self,
            "UPDATE app.run_lease l SET
            completion_code=CASE WHEN $6::bigint IS NULL THEN $4::text
                ELSE jsonb_build_object('completion',$4::text::jsonb,
                    'retry_deadline_ms',least(l.deadline_ms,$6))::text END,
            deadline_ms=least(l.deadline_ms,$5)
            WHERE run_id=$1 AND generation=$2 AND owner_epoch=$3 AND completion_code IS NULL
            AND (task_id IS NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id
            AND t.status='running' AND t.ended_at IS NULL AND t.run_generation=l.generation))",
            &run.id,
            run.generation,
            epoch,
            completion.encode()?,
            now(),
            retry_deadline
        ) == 1
        {
            self.invalidate_runtime();
            self.notify_on_commit("runtime.stop");
        }
        Ok(())
    }

    /// Take over bookkeeping only. Expired markers cannot authorize a new
    /// invocation. Never convert an unconfirmed model permit into queued work.
    pub(super) async fn recover_completions(&mut self, at: i64) -> Result<bool> {
        let changed = exec!(self,"UPDATE app.run_lease l SET deadline_ms=least(l.deadline_ms,$1),owner_epoch=$2,
            completion_code=coalesce(l.completion_code,$3)
            WHERE (l.completion_code IS NOT NULL OR EXISTS(
                SELECT FROM app.model_invocations m WHERE m.run_id=l.run_id AND m.status IN ('in_flight','unknown')))
            AND (l.task_id IS NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id
                AND t.status='running' AND t.ended_at IS NULL AND t.run_generation=l.generation))",
            at,number(self.fence().epoch())?,Completion::Failure(FailureCode::UnknownEffect).encode()?);
        Ok(changed != 0)
    }

    pub(super) async fn withdrawn_before_start(&mut self, run: &Run) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.session_checkpoint WHERE conversation_id=$1 AND through>$2)
          AND NOT EXISTS(SELECT FROM app.model_invocations WHERE run_id=$3)",&run.conversation,run.through,&run.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_class_keeps_local_failures_distinct_and_discards_details() {
        let db = Completion::from_exit(&Err(CoreError::Busy));
        let runner = Completion::from_exit(&Ok(Some(RunOutcome::Recoverable(
            FailureCode::Disconnected,
        ))));
        let unknown = Completion::from_exit(&Err(CoreError::UnknownEffect));
        let shutdown = Completion::from_exit(&Err(CoreError::ServiceStopping));
        assert_eq!(shutdown, Completion::Shutdown);
        assert!(!shutdown.transient());
        assert_ne!(shutdown, Completion::from_exit(&Err(CoreError::StaleFence)));
        for class in [
            db,
            runner,
            unknown,
            shutdown,
            Completion::Unstarted,
            Completion::Park,
        ] {
            assert_eq!(
                Completion::expired(Some(&class.encode().unwrap())),
                (class, RetryWindow::Closed)
            );
        }
        assert!(db.text().contains("存储"));
        assert!(runner.text().contains("执行器"));
        assert!(unknown.text().contains("核对"));
        let error = CoreError::Legacy {
            status: 500,
            message: "synthetic-private".into(),
            code: None,
        };
        assert!(
            !Completion::from_exit(&Err(error))
                .encode()
                .unwrap()
                .contains("synthetic-private")
        );
        assert_eq!(
            Completion::expired(None),
            (
                Completion::Failure(FailureCode::ModelTimeout),
                RetryWindow::Closed
            )
        );
    }

    #[test]
    fn deferral_preserves_but_never_extends_the_retry_window() {
        for at in [99, 100, 101] {
            assert_eq!(RetryWindow::Direct.open(100, 110, at), at < 100);
            assert_eq!(RetryWindow::Direct.open(110, 100, at), at < 100);
            assert_eq!(RetryWindow::Deferred(100).open(80, 80, at), at < 100);
            assert!(!RetryWindow::Closed.open(110, 110, at));
        }
    }

    #[test]
    fn only_a_complete_transient_marker_recovers_its_original_retry_deadline() {
        let limited = Completion::Failure(FailureCode::RateLimited);
        assert_eq!(
            Completion::expired(Some(
                r#"{"completion":{"failure":"rate_limited"},"retry_deadline_ms":123}"#
            )),
            (limited, RetryWindow::Deferred(123))
        );
        assert_eq!(
            Completion::expired(Some(r#"{"failure":"rate_limited"}"#)),
            (limited, RetryWindow::Closed)
        );
        for malformed in [
            r#"{"completion":{"failure":"rate_limited"}}"#,
            r#"{"completion":"unstarted","retry_deadline_ms":123}"#,
            r#"{"completion":{"failure":"unknown_effect"},"retry_deadline_ms":123}"#,
            r#"{"completion":{"failure":"rate_limited"},"retry_deadline_ms":"123"}"#,
        ] {
            assert_eq!(
                Completion::expired(Some(malformed)),
                (
                    Completion::Failure(FailureCode::Internal),
                    RetryWindow::Closed
                )
            );
        }
    }
}
