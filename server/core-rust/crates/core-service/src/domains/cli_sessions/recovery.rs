use super::*;
impl Hub {
    /// Claim and journal a no-fallback steer before emitting its only frame.
    pub(super) async fn team_steer(
        &self,
        mut tx: PgWrite,
        key: &str,
        mut b: Value,
    ) -> Result<Value> {
        let (d, _) = split(key)?;
        let req = string(&b, "requestId")?.to_owned();
        let actor = string(&b, "actor")?.to_owned();
        if !req.starts_with("team-steer:") || b["clientMessageId"] != req {
            return Err(CoreError::Invalid);
        }
        let c = &self.0.cipher;
        b["noQueueFallback"] = json!(true);
        let receipt = tx.cli_submit(key, &b, c).await?;
        let saved = tx.cli_team_receipt(key, &req, &actor, c).await?;
        if receipt["status"] != "pending" {
            return Ok(saved);
        }
        let (socket, via) = {
            let links = self.links()?;
            let l = links
                .get(d)
                .filter(|l| l.ready)
                .ok_or(err(CliErrorCode::DeviceOffline))?;
            let s = l
                .sessions
                .get(key)
                .filter(|s| s["state"] == "running" && s["archived"] != true)
                .ok_or(err(CliErrorCode::TurnChanged))?;
            (l.socket, s["sendVia"].as_str().map(str::to_owned))
        };
        let mut op = tx
            .cli_claim_for(
                key,
                socket,
                via.as_deref(),
                c,
                Some(string(&saved, "outboxId")?),
            )
            .await?
            .ok_or(CoreError::Busy)?;
        self.deliver_media(&mut tx, d, &mut op.args).await?;
        let claimed = tx.cli_team_receipt(key, &req, &actor, c).await?;
        tx.commit().await?;
        self.register_images(&op.args).await?;
        self.dispatch(op, socket)?;
        self.publish_queue(key).await?;
        Ok(claimed)
    }
    fn idle_generation(&self, key: &str) -> Result<Option<Uuid>> {
        let (d, _) = split(key)?;
        Ok(self
            .links()?
            .get(d)
            .filter(|l| {
                l.ready
                    && l.sessions
                        .get(key)
                        .is_some_and(|s| s["state"] == "idle" && s["archived"] != true)
            })
            .map(|l| l.socket))
    }
    pub(super) async fn team_receipt(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        request: &str,
        actor: &str,
        call: &Call,
    ) -> Result<Value> {
        if !matches!(ctx.principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let (d, r) = split(key)?;
        let read = || async {
            self.0
                .store
                .read(ctx)
                .await?
                .cli_team_receipt(key, request, actor, &self.0.cipher)
                .await
        };
        let mut before = read().await?;
        if before["proof"].is_null() {
            return Ok(before);
        }
        let Some(socket) = self.idle_generation(key)? else {
            before.as_object_mut().unwrap().remove("proof");
            return Ok(before);
        };
        // Only the current device can provide negative evidence. A failed live
        // read may still allow D23's same-clock grace period, never a cache hit.
        let page = self
            .query_op(
                d,
                socket,
                "read",
                json!({"ref":r,"view":"conversation","limit":40}),
                call,
            )
            .await
            .ok()
            .filter(|p| p["view"] == "conversation");
        let mut latest = read().await?;
        if before != latest || self.idle_generation(key)? != Some(socket) {
            latest
                .as_object_mut()
                .ok_or(CoreError::Internal)?
                .remove("proof");
            return Ok(latest);
        }
        let proof = &mut latest["proof"];
        for k in ["idle", "synced", "sameLink", "sameTurn"] {
            proof[k] = json!(true)
        }
        proof["page"] = json!(page);
        Ok(latest)
    }
}
