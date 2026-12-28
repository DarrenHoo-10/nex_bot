//! D09 admission uses the same D08 authorization, D25 live directory and
//! owner model as the ordinary interactive paths. The reviewer never sends
//! device frames while the result transaction is open.
use super::*;
use core_domain::domains::{
    approvals::{Gate, Model, Origin, Pending, Review, Reviewer, Verdict},
    models::{SessionCheck, network::Network},
};
use core_store::{domains::approvals::Auto, postgres::PgWrite};
use domains::{
    approvals::{Execution, Reviews},
    cli_sessions::Hub,
};
use serde_json::Value;

struct Adapter {
    hub: Hub,
    runtime: Arc<Execution>,
    cipher: Arc<WorkspaceCipher>,
    network: Network,
    auth: Arc<WorkspaceAuth>,
}
pub(super) fn install(
    state: http::AppState,
    auth: Arc<WorkspaceAuth>,
    job: WorkspaceContext,
    network: Network,
) -> Result<http::AppState> {
    let cipher = state.service::<WorkspaceCipher>()?;
    let hub = state.service::<Hub>()?;
    let reviewer = Adapter {
        hub: (*hub).clone(),
        runtime: state.service()?,
        cipher: cipher.clone(),
        network: network.clone(),
        auth,
    };
    let model = summary::Summary::new(state.store()?.clone(), job, cipher, network);
    Ok(state.with_service(Reviews {
        reviewer: Box::new(reviewer),
        model: Box::new(model),
    }))
}

impl Reviewer<PgWrite> for Adapter {
    fn resolve<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        selection: &'a Value,
    ) -> Pending<'a, Option<Model>> {
        Box::pin(summary::approval::resolve(
            tx,
            &self.cipher,
            &self.network,
            selection,
        ))
    }
    fn current<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        source: &'a str,
        id: &'a str,
    ) -> Pending<'a, Option<Review>> {
        Box::pin(async move {
            if tx.cli_paused().await? {
                return Ok(None);
            }
            if source == "NexBot" {
                tx.bot_review(id, &*self.runtime.0).await
            } else {
                tx.cli_review(source, id, &self.cipher, |key| self.hub.review_session(key))
                    .await
            }
        })
    }
    fn authorized<'a>(&'a self, ctx: &'a WorkspaceContext, r: &'a Review) -> Pending<'a, ()> {
        Box::pin(async move {
            match &r.origin {
                Origin::Bot { authorization, .. } => {
                    self.auth.recheck_job(ctx, authorization).await
                }
                Origin::Cli(card) => self.hub.check_review(card),
            }
        })
    }
    fn apply_cli<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        request: &'a Review,
        result: &'a Verdict,
    ) -> Pending<'a, ()> {
        Box::pin(self.hub.reserve_review(tx, request, result))
    }
}

pub(super) async fn queue(
    tx: &mut PgWrite,
    auto: &Auto<'_>,
    source: &str,
    id: &str,
) -> Result<Gate> {
    // Inspect the switch before reading any conversation or decrypting context.
    if !tx.reviews_enabled().await? || tx.cli_paused().await? {
        return Ok(Gate::Pass);
    }
    let Some(request) = auto.reviewer.current(tx, source, id).await? else {
        return Ok(Gate::Owner);
    };
    tx.queue_review(auto, &request).await
}

impl cli::Delivery {
    pub(super) async fn queue_cli(&self, tx: &mut PgWrite, key: &str, id: &str) -> Result<bool> {
        let app = self.app()?;
        let runtime = app.service::<Execution>()?;
        let keyring = app.service::<VaultKey>()?;
        let reviews = app.service::<Reviews>()?;
        let auto = Auto {
            key: &keyring,
            runtime: &*runtime.0,
            reviewer: &*reviews.reviewer,
        };
        let engine = key.split(':').nth(1).ok_or(CoreError::Invalid)?;
        Ok(queue(tx, &auto, engine, id).await? != Gate::Pass)
    }
}

#[cfg(test)]
#[path = "auto_approval_tests.rs"]
mod tests;
