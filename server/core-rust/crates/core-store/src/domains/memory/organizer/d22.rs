//! D22 binding. Register MemorySource for Domain::Memory in Runtime and
//! pass the same permission policy to Queue and MemorySource.
use super::*;
use core_domain::domains::external_bots::{
    Runtime,
    organizer::{Check, Domain, Material, Receipt, Source, Sources},
};

pub struct Queue {
    pub runtime: Arc<dyn Runtime<PgWrite>>,
    pub access: Arc<dyn Access>,
}

fn source(id: &str, version: i64) -> Source {
    Source {
        domain: Domain::Memory,
        id: id.into(),
        version,
    }
}
fn state(receipt: Receipt) -> OrganizerState {
    match receipt {
        Receipt::Pending => OrganizerState::Pending,
        Receipt::Accepted => OrganizerState::Accepted,
        Receipt::TaskUndelivered => OrganizerState::TaskUndelivered,
        Receipt::RequestDropped => OrganizerState::RequestDropped,
    }
}
impl Organizer<PgWrite> for Queue {
    fn allowed<'a>(&'a self, tx: &'a mut PgWrite, bot: &'a str) -> Reply<'a, bool> {
        self.access.allowed(tx, bot)
    }
    fn enqueue<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        target: &'a str,
        job: &'a Work,
    ) -> Reply<'a, OrganizerState> {
        Box::pin(async move {
            let version = job.settings["version"]
                .as_i64()
                .ok_or(CoreError::Internal)?;
            let (instruction, content) = material(job)?;
            let item = source(&job.id, version);
            tx.organizer_enqueue(
                self.runtime.as_ref(),
                target,
                &item,
                &Material {
                    instruction,
                    content,
                },
            )
            .await
            .map(state)
        })
    }
    fn receipt<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        version: i64,
    ) -> Reply<'a, Option<OrganizerState>> {
        Box::pin(async move { Ok(tx.organizer_receipt(&source(id, version)).await?.map(state)) })
    }
    fn cancel<'a>(&'a self, tx: &'a mut PgWrite) -> Reply<'a, ()> {
        Box::pin(async move { tx.organizer_cancel(None).await })
    }
}

impl Sources<PgWrite> for MemorySource {
    fn material<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        item: &'a Source,
    ) -> Reply<'a, Option<Material>> {
        Box::pin(async move {
            if item.domain != Domain::Memory {
                return Ok(None);
            }
            Ok(self.material(tx, bot, &item.id, item.version).await?.map(
                |(instruction, content)| Material {
                    instruction,
                    content,
                },
            ))
        })
    }
    fn apply<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        item: &'a Source,
        answer: &'a Value,
    ) -> Reply<'a, Check> {
        Box::pin(async move {
            if item.domain != Domain::Memory {
                return Ok(Check::Dropped);
            }
            Ok(
                match self.apply(tx, bot, &item.id, item.version, answer).await? {
                    Verdict::Applied => Check::Applied,
                    Verdict::Dropped => Check::Dropped,
                    Verdict::Invalid(reason) => Check::Invalid(reason),
                },
            )
        })
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
