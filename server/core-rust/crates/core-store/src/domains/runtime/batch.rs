use super::*;

/// Every deferred item has a durable retry time. Only completed work is
/// progress for immediate rescheduling, even when every item was tried.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatchProgress {
    pub attempted: u64,
    pub completed: u64,
    pub more: bool,
}

impl BatchProgress {
    pub(super) fn new(more: bool) -> Self {
        Self {
            more,
            ..Self::default()
        }
    }

    pub(super) fn record(&mut self, completed: bool) {
        self.attempted += 1;
        self.completed += u64::from(completed);
    }
}

impl PgWrite {
    /// Only a rolled-back item can be deferred. Losing the fence or failing
    /// to restore the transaction must abort the whole batch.
    pub(super) async fn finish_runtime_item(
        &mut self,
        kind: &str,
        key: &str,
        at: i64,
        result: Result<bool>,
    ) -> Result<bool> {
        let reason = match self.end_item(result).await? {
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
            Err(CoreError::Timeout) => "timeout",
            Err(CoreError::MissingService) => "unavailable",
            Err(CoreError::Invalid) => "invalid",
            Err(CoreError::Forbidden | CoreError::Unauthorized) => "denied",
            Err(_) => "internal",
        };
        // The expire queue also owns deferred runner exits. Bound their
        // recovery lag after an outage, without changing prune/stop cadence.
        let cap = if kind == "expire" {
            60_000_i64
        } else {
            i64::MAX
        };
        exec!(
            self,
            "INSERT INTO app.runtime_batch_retry(wid,kind,item,reason,attempts,next_ms)
              VALUES(app.current_wid(),$1,$2,$3,1,$4::bigint+5000)
              ON CONFLICT(wid,kind,item) DO UPDATE SET reason=excluded.reason,
              attempts=least(10,runtime_batch_retry.attempts+1),
              next_ms=$4::bigint+least($5::bigint,5000::bigint*(1<<least(9,runtime_batch_retry.attempts)))",
            kind,
            key,
            reason,
            at,
            cap
        );
        Ok(false)
    }
}
