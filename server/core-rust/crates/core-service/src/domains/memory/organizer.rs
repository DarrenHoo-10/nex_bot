//! D27 dispatches through D22 only when the owner selected an organizer.
//! The model receives work exclusively through the ordinary D27 fallback.
use super::*;
use crate::domains::external_bots::External;
use core_store::postgres::PgWrite;

struct Delivery {
    downstream: Arc<Ports>,
    external: Arc<External>,
}
impl MemoryPorts<PgRead, PgWrite> for Delivery {
    fn finance<'a>(&'a self, tx: &'a mut PgRead, session: &'a str) -> Reply<'a, bool> {
        self.downstream.finance(tx, session)
    }
    fn allowed<'a>(&'a self, tx: &'a mut PgRead, bot: &'a str) -> Reply<'a, bool> {
        self.downstream.allowed(tx, bot)
    }
    fn reflect<'a>(&'a self, bot: &'a str, query: &'a str, facts: Vec<Value>) -> Reply<'a, Value> {
        self.downstream.reflect(bot, query, facts)
    }
    fn submit<'a>(&'a self, tx: &'a mut PgWrite, job: &'a Work) -> Reply<'a, ()> {
        if job.organizer.is_some() {
            Box::pin(tx.enqueue_memory_organizer(&*self.external.port, job))
        } else {
            self.downstream.submit(tx, job)
        }
    }
}
impl Config {
    pub(crate) fn with_organizer(mut self, external: Arc<External>) -> Self {
        self.ports = Arc::new(Delivery {
            downstream: self.ports,
            external,
        });
        self
    }
}
