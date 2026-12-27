//! Fetch only over the link that owns the completed turn. No network reads
//! run under the workflow lock. A newer generation invalidates every capture.
use super::*;
use core_domain::{
    access::WriteFence,
    domains::teams::{BotInputs, shots},
};

struct Collection<'a> {
    hub: &'a Hub,
    key: &'a str,
    device: &'a str,
    reference: &'a str,
    socket: Uuid,
    generation: Option<Uuid>,
    turn: i64,
    account: &'a Value,
}
impl Collection<'_> {
    fn current(&self) -> Result<()> {
        if self.hub.links()?.get(self.device).is_some_and(|l| {
            l.ready
                && l.socket == self.socket
                && l.generations.get(self.key).copied() == self.generation
                && l.turns.get(self.key).copied() == Some(self.turn)
                && l.sessions.get(self.key).is_some_and(|s| {
                    s["accountId"] == *self.account
                        && s["state"] == "idle"
                        && s["hidden"] != true
                        && s["archived"] != true
                })
        }) {
            Ok(())
        } else {
            Err(CoreError::Busy)
        }
    }
}
impl shots::Source for Collection<'_> {
    fn read<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        key: &'a str,
        path: &'a str,
        root: &'a str,
        max: usize,
    ) -> shots::Read<'a> {
        Box::pin(async move {
            self.hub.check(ctx)?;
            if key != self.key || max > shots::MAX_BYTES {
                return Err(CoreError::Forbidden);
            }
            self.current()?;
            let v = self
                .hub
                .query_op(
                    self.device,
                    self.socket,
                    "file",
                    json!({"ref":self.reference,"path":path,"root":root,"maxBytes":max}),
                    &self.hub.call(),
                )
                .await?;
            self.current()?;
            Ok(shots::File {
                path: string(&v, "path")?.to_owned(),
                bytes: files::bytes(&v)?,
                truncated: v["truncated"] == true,
            })
        })
    }
}

impl Hub {
    pub(crate) async fn collect_team_result(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        port: &dyn BotInputs<PgWrite>,
        plan: &Value,
    ) -> Result<bool> {
        self.check(ctx)?;
        if !matches!(ctx.principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let key = string(plan, "key")?;
        let (device, reference) = split(key)?;
        // A retry may be reading an earlier dispatch after a newer turn.
        // Pin the current watermark for the entire device read.
        let turn = plan["observedTurn"].as_i64().ok_or(CoreError::Invalid)?;
        let sent = plan["sent"].as_i64().ok_or(CoreError::Invalid)?;
        let source = {
            let links = self.links()?;
            let link = links.get(device).ok_or(CoreError::Busy)?;
            Collection {
                hub: self,
                key,
                device,
                reference,
                socket: link.socket,
                generation: link.generations.get(key).copied(),
                turn,
                account: &plan["account"],
            }
        };
        source.current()?;
        self.0.store.validate(ctx, fence).await?;
        let page = self
            .query_op(
                device,
                source.socket,
                "read",
                json!({"ref":reference,"view":"conversation","limit":200}),
                &self.call(),
            )
            .await?;
        source.current()?;
        let Some(body) = super::super::teams::dispatch_reply(&page, plan) else {
            return Ok(false);
        };
        let pictures = self
            .0
            .store
            .read(ctx)
            .await?
            .team_capture_plan(key, sent, body)
            .await?;
        let batch = if let Some(pictures) = pictures {
            super::super::teams::shots::collect(&source, ctx, &pictures).await
        } else {
            None
        };
        let mut tx = self.0.store.write(ctx, fence).await?;
        tx.lock_workflow().await?;
        source.current()?;
        tx.cli_connected(device, source.socket).await?;
        if !tx.team_finish_result(port, plan, body, batch).await? {
            return Ok(false);
        }
        source.current()?;
        tx.commit().await?;
        Ok(true)
    }
}
