use super::*;
use core_domain::domains::approvals::{Cli, Origin, Review};

impl Hub {
    pub(crate) fn review_session(&self, key: &str) -> Option<(Uuid, Uuid, Value)> {
        let (device, _) = session_key(key)?;
        let links = self.links().ok()?;
        let link = links.get(device).filter(|l| l.ready && l.installed)?;
        let session = link.sessions.get(key)?;
        if session["archived"] == true || session["hidden"] == true || session["state"] == "stopped"
        {
            return None;
        }
        Some((
            link.socket,
            *link.review_generations.get(key)?,
            session.clone(),
        ))
    }
    pub(crate) fn check_review(&self, c: &Cli) -> Result<()> {
        if self.0.store.revoked().is_cancelled()
            || !self
                .review_session(&c.key)
                .is_some_and(|(socket, generation, s)| {
                    socket == c.link_generation
                        && generation == c.live_generation
                        // The stored fingerprint uses serialized JSON, including
                        // quotes around strings and explicit nulls.
                        && serde_json::to_string(&s["terminal"]).is_ok_and(|v|v==c.terminal)
                        && serde_json::to_string(&s["permissions"]).is_ok_and(|v|v==c.permissions)
                        && s["cwd"] == c.cwd
                        && s["accountId"].as_str() == c.account_id.as_deref()
                })
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    #[cfg(feature = "site")]
    pub(crate) async fn reserve_review(
        &self,
        tx: &mut PgWrite,
        review: &Review,
        result: &core_domain::domains::approvals::Verdict,
    ) -> Result<()> {
        let Origin::Cli(card) = &review.origin else {
            return Err(CoreError::Invalid);
        };
        self.check_review(card)?;
        let (device, _) = split(&card.key)?;
        let mut args = json!({"id":review.id,"decision":result.decision});
        if result.decision == "deny" {
            args["message"] = json!(result.reason);
        }
        let op = Operation {
            source: &format!("auto-approval:{}", review.id),
            device,
            actor: "system",
            op: "answer",
            args: &args,
            socket: card.link_generation,
            timeout: timeout_ms("answer"),
            via: None,
        };
        if !matches!(
            tx.cli_reserve(&op, &self.0.cipher).await?,
            Reservation::New(_)
        ) {
            return Err(CoreError::Conflict);
        }
        let guard = self.clone();
        let card = card.clone();
        tx.check_before_commit(Arc::new(move || guard.check_review(&card)));
        Ok(())
    }
    pub(crate) async fn publish_review_requests(&self, key: &str) -> Result<()> {
        let cards = self
            .0
            .store
            .read(&self.0.job)
            .await?
            .cli_requests(Some(key), &self.0.cipher)
            .await?;
        self.emit(json!({"type":"requests","key":key,"requests":cards}));
        self.overview_mark_requests_dirty();
        self.sync_overview_best_effort(&self.0.job).await;
        Ok(())
    }
    pub(crate) async fn flush_review(&self, request: &Review) -> Result<()> {
        let Origin::Cli(card) = &request.origin else {
            return Ok(());
        };
        let socket = card.link_generation;
        let call = self.call();
        let mut tx = self.write(&self.0.job, &call).await?;
        let Some(op) = tx
            .take_review_answer(&request.id, &card.key, socket, &self.0.cipher)
            .await?
        else {
            return Ok(());
        };
        if op.timeout <= 0
            || self.check_review(card).is_err()
            || tx.cli_paused().await?
            || !tx.cli_pin_device(&op.device, socket).await?
        {
            tx.cli_unsent(&op.id, socket, &self.0.cipher).await?;
            tx.commit().await?;
            return Ok(());
        }
        let guard = self.clone();
        let card = card.clone();
        tx.check_before_commit(Arc::new(move || guard.check_review(&card)));
        self.commit_dispatch(tx, op, socket, &call).await
    }
}
