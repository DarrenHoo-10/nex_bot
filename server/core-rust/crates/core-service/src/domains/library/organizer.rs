//! D26 binding. The selected external assistant and the bot whose material
//! is being processed are different identities. Selection here is a routing
//! hint only. D22 rechecks the live choice through the owner on every access.
use super::{Reply, Workers};
use crate::domains::external_bots::External;
use core_domain::domains::{
    external_bots::organizer::{Domain, Material, Receipt},
    library::work::{Answer, Batch, Cursor, Flight, Organizer, Request, organizer_source},
};
use core_store::postgres::PgWrite;
use std::sync::Arc;

struct Bound<F> {
    external: Arc<External>,
    owner: Arc<Workers>,
    selected: F,
}

impl Workers {
    /// Keep the existing D15, D25 and business-result adapters. Only D22
    /// owns the external queue, receipt states and bot-facing protocol.
    pub fn with_external(
        self,
        external: Arc<External>,
        selected: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self::bind_external(Arc::new(self), external, selected)
    }
    pub fn bind_external(
        owner: Arc<Self>,
        external: Arc<External>,
        selected: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self(Box::new(Bound {
            external,
            owner,
            selected,
        }))
    }
}
impl<F: Fn(&str) -> Option<String> + Send + Sync> Organizer<PgWrite> for Bound<F> {
    fn organized(&self, lane: &str) -> bool {
        self.selected_organizer(lane).is_some()
    }
    fn selected_organizer(&self, lane: &str) -> Option<String> {
        self.external
            .port
            .organizer(Domain::Library)
            .filter(|p| p.available())?;
        (self.selected)(lane)
    }
    fn window(&self, bot: &str) -> usize {
        self.owner.0.window(bot)
    }
    fn inbox<'a>(&'a self, tx: &'a mut PgWrite, r: Request<'a>) -> Reply<'a, Answer> {
        Box::pin(async move {
            let lane = if r.purpose == "nexagent-matters" {
                "matters".to_string()
            } else {
                format!("library:{}", r.bot)
            };
            let Some(bot) = self.selected_organizer(&lane) else {
                return Ok(Answer::Unavailable);
            };
            // The synchronous selection is a scheduling hint. The writer
            // owns the current workspace choice and the author's access.
            if matches!(core_store::ReadTx::context(tx).principal(),core_domain::access::Principal::Job(name) if name=="workspace")
                && (tx.selected_memory_organizer().await?.as_deref() != Some(&bot)
                    || !tx.memory_search_allowed(r.bot).await?)
            {
                return Ok(Answer::Dropped);
            }
            let material = Material {
                instruction: r.instruction.to_owned(),
                content: r.data.to_string(),
            };
            let source = organizer_source(r.key, r.version);
            match tx
                .organizer_enqueue(&*self.external.port, &bot, &source, &material)
                .await?
            {
                Receipt::Pending | Receipt::Accepted => Ok(Answer::Pending),
                Receipt::TaskUndelivered => Ok(Answer::Failed),
                Receipt::RequestDropped => Ok(Answer::Dropped),
            }
        })
    }
    fn receipt<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        external: bool,
    ) -> Reply<'a, Answer> {
        if external {
            // No version, no authority to consume a result from another attempt.
            return Box::pin(async { Ok(Answer::Pending) });
        }
        self.owner.0.receipt(tx, key, false)
    }
    fn receipt_for<'a>(&'a self, tx: &'a mut PgWrite, f: &'a Flight) -> Reply<'a, Answer> {
        Box::pin(async move {
            if !f.external {
                return self.owner.0.receipt_for(tx, f).await;
            }
            match tx
                .organizer_receipt(&organizer_source(&f.key, f.started))
                .await?
            {
                Some(Receipt::Pending) | None => Ok(Answer::Pending),
                Some(Receipt::RequestDropped) => Ok(Answer::Dropped),
                Some(Receipt::TaskUndelivered) => Ok(Answer::Failed),
                // An accepted answer is never permission to send again.
                // The owner supplies the validated business result only.
                Some(Receipt::Accepted) => match self.owner.0.receipt_for(tx, f).await? {
                    Answer::Ready(value) => Ok(Answer::Ready(value)),
                    Answer::Dropped => Ok(Answer::Dropped),
                    _ => Ok(Answer::Pending),
                },
            }
        })
    }
    fn model<'a>(&'a self, tx: &'a mut PgWrite, r: Request<'a>) -> Reply<'a, Answer> {
        self.owner.0.model(tx, r)
    }
    fn turns<'a>(&'a self, tx: &'a mut PgWrite, c: &'a Cursor) -> Reply<'a, Option<Batch>> {
        self.owner.0.turns(tx, c)
    }
    fn read_turns<'a>(
        &'a self,
        tx: &'a mut super::PgRead,
        c: &'a Cursor,
    ) -> Reply<'a, Option<Batch>> {
        self.owner.0.read_turns(tx, c)
    }
    fn folders<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        after: &'a str,
        limit: i64,
    ) -> Reply<'a, Vec<(String, String)>> {
        self.owner.0.folders(tx, after, limit)
    }
}
