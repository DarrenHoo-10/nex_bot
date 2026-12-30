//! Wait with no read snapshot, write transaction or run lease. A queue
//! observation identifies no live generation, so a stop/withdrawal invalidates
//! the observation. Only a fresh eligible candidate may be claimed afterwards.
use super::*;

impl Queue {
    pub(super) async fn wait_for_slot(
        &mut self,
        waiting: impl Future<Output = Result<Reservation>>,
        watch: &mut RuntimeWatch,
        stop: &CancellationToken,
        revoked: &CancellationToken,
    ) -> Result<Option<Reservation>> {
        tokio::select! {
            biased;
            () = revoked.cancelled() => Err(CoreError::StaleFence),
            () = stop.cancelled() => Ok(None),
            () = watch.changed() => Ok(None),
            Some(joined) = self.active.join_next_with_id() => {
                self.finished(joined)?;
                Ok(None)
            }
            result = waiting => result.map(Some),
        }
    }
}
