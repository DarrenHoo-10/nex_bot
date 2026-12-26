use super::*;

impl PgWrite {
    /// Delegates savepoint isolation to the shared `PgWrite::end_item` helper
    /// and records local retry backoff without dispatching any external effect.
    pub(super) async fn finish_runtime_item(
        &mut self,
        kind: &str,
        key: &str,
        at: i64,
        result: Result<bool>,
    ) -> Result<bool> {
        let outcome = self.end_item(result).await?;
        let reason = match outcome {
            Ok(true) => {
                exec!(
                    self,
                    "DELETE FROM app.runtime_batch_retry WHERE kind=$1 AND item=$2",
                    kind,
                    key
                );
                return Ok(true);
            }
            Ok(false) => "in_use",
            Err(CoreError::Conflict) => "conflict",
            Err(CoreError::Busy) => "busy",
            Err(CoreError::StaleFence) => "stale",
            Err(CoreError::Timeout) => "timeout",
            Err(CoreError::MissingService) => "unavailable",
            Err(CoreError::Invalid) => "invalid",
            Err(CoreError::Forbidden | CoreError::Unauthorized) => "denied",
            Err(_) => "internal",
        };
        // Retry only local bookkeeping. This never dispatches an effect.
        exec!(
            self,
            "INSERT INTO app.runtime_batch_retry(wid,kind,item,reason,attempts,next_ms)
              VALUES(app.current_wid(),$1,$2,$3,1,$4::bigint+5000)
              ON CONFLICT(wid,kind,item) DO UPDATE SET reason=excluded.reason,
              attempts=least(10,runtime_batch_retry.attempts+1),
              next_ms=$4::bigint+5000::bigint*(1<<least(9,runtime_batch_retry.attempts))",
            kind,
            key,
            reason,
            at
        );
        Ok(false)
    }
}
