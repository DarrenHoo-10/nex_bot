use super::*;
impl Hub {
    pub(super) async fn steer_entry(
        &self,
        ctx: &WorkspaceContext,
        b: &Value,
        call: &Call,
    ) -> Result<Value> {
        let mut tx = self.write_workflow(ctx, call).await?;
        let id = string(b, "entryId")?;
        let key = tx.cli_queue_key(id).await?.ok_or(CoreError::NotFound)?;
        let (d, _) = split(&key)?;
        let (socket, via) = self.ready_steer(&key)?;
        let mut result = tx.cli_edit("queue/steer", b, &self.0.cipher).await?;
        if result["entry"]["status"] != "pending" {
            return Ok(result);
        }
        let op = tx
            .cli_claim_for(&key, socket, via.as_deref(), &self.0.cipher, Some(id))
            .await?;
        if let Some(mut op) = op {
            if matches!(op.op.as_str(), "send" | "steer") {
                self.deliver_media(&mut tx, d, &mut op.args).await?;
            }
            self.commit_dispatch(tx, op, socket, call).await?;
            if self.publish_queue(&key).await.is_none() {
                return Ok(result);
            }
            self.wait_delivery(ctx, id, call).await?;
            result = self
                .0
                .store
                .read(ctx)
                .await?
                .cli_entry_view(id, &self.0.cipher)
                .await?;
        } else if result["entry"]["version"] != b["expectedVersion"] {
            return Err(err(CliErrorCode::Busy));
        }
        Ok(result)
    }
    pub(super) fn ready_steer(&self, key: &str) -> Result<(Uuid, Option<String>)> {
        let (d, _) = split(key)?;
        let links = self.links()?;
        let l = links.get(d).ok_or(err(CliErrorCode::DeviceOffline))?;
        if !l.ready {
            return Err(err(CliErrorCode::Busy));
        }
        let s = l.sessions.get(key).ok_or(CoreError::NotFound)?;
        let managed =
            s["liveIn"] == "nexbot" && s["terminal"].as_str().is_some_and(|t| !t.is_empty());
        if s["state"] != "idle"
            && !(managed
                || matches!(s["sendVia"].as_str(), Some("rpc" | "acp" | "host"))
                || s["engine"] == "claude" && s["sendVia"] == "inbox" && l.cap.has("inboxSteer"))
        {
            return Err(err(CliErrorCode::TurnChanged));
        }
        Ok((l.socket, s["sendVia"].as_str().map(str::to_owned)))
    }
}
