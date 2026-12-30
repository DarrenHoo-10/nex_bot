//! A reservation owns either a free process slot or the one-use process
//! already occupying it. No run data is sent to a speculative child.
use super::{PiPrewarm, Supervisor, tree::Tree, warm::Refill};
use core_domain::{CoreError, Result};
use core_wire::runner::v1::Mode;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct Reservation {
    mode: Mode,
    resource: Resource,
}

pub(super) enum Resource {
    Cold(OwnedSemaphorePermit),
    Warm(Box<Tree>, Refill),
}

impl Supervisor {
    fn slots(&self, mode: Mode) -> &Arc<Semaphore> {
        match mode {
            Mode::Answer => &self.chat_slots,
            Mode::Maintain => &self.maintenance_slots,
        }
    }

    pub(super) fn pool(&self, mode: Mode) -> Option<&PiPrewarm> {
        self.prewarm.as_ref().filter(|_| mode == Mode::Answer)
    }

    fn check_admission(&self, mode: Mode) -> Result<()> {
        if self.slots(mode).is_closed()
            || self.reaper.stopping()
            || self.pool(mode).is_some_and(PiPrewarm::stopping)
        {
            return Err(CoreError::Busy);
        }
        Ok(())
    }

    /// Cancel by dropping this future. Admission must precede a durable claim.
    pub async fn reserve(&self, mode: Mode) -> Result<Reservation> {
        let mut stopping = self.reaper.live_guard();
        self.check_admission(mode)?;
        let slots = self.slots(mode);
        let resource = tokio::select! {
            biased;
            _ = stopping.changed() => return Err(CoreError::Busy),
            result = async {
                match self.pool(mode) {
                    Some(pool) => pool.reserve(slots).await,
                    None => slots.clone().acquire_owned().await
                        .map(Resource::Cold).map_err(|_| CoreError::Busy),
                }
            } => result?,
        };
        self.check_admission(mode)?;
        Ok(Reservation { mode, resource })
    }

    pub(super) fn redeem(&self, ticket: Reservation, mode: Mode) -> Result<Resource> {
        if ticket.mode != mode {
            return Err(CoreError::Invalid);
        }
        self.check_admission(mode)?;
        let slots = self.slots(mode);
        match ticket.resource {
            Resource::Cold(permit) if Arc::ptr_eq(permit.semaphore(), slots) => {
                Ok(Resource::Cold(permit))
            }
            Resource::Warm(mut tree, owner)
                if self.pool(mode).is_some_and(|p| owner.belongs_to(p)) =>
            {
                tree.activate(slots)?;
                Ok(Resource::Warm(tree, owner))
            }
            _ => Err(CoreError::Invalid),
        }
    }
}
