//! D23 conducts writes through D25's transactional intent check. A snapshot
//! is a local view and may change while the caller waits for a database lock.
use super::*;
use core_domain::{
    access::WriteFence,
    domains::teams::{Reply, Sessions as TeamSessions, Snapshot},
};

impl TeamSessions for Hub {
    fn snapshot(&self, ctx: &WorkspaceContext) -> Result<Snapshot> {
        // Jobs start concurrently. Never reconcile a team delivery against
        // a previous boot's claimed entry while D25 is still recovering it.
        if matches!(ctx.principal(), Principal::Job(_)) && self.0.queue_recovered.get().is_none() {
            return Err(CoreError::Busy);
        }
        let mut live = self.team_snapshot(ctx)?;
        let devices: Vec<Value> =
            serde_json::from_value(live["devices"].take()).map_err(|_| CoreError::Internal)?;
        let sessions =
            serde_json::from_value(live["sessions"].take()).map_err(|_| CoreError::Internal)?;
        let generation = if let Principal::Device(id) = ctx.principal() {
            devices
                .iter()
                .find(|v| v["id"] == *id)
                .and_then(|v| v["generation"].as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
        } else {
            None
        };
        Ok(Snapshot {
            generation,
            synced: devices.iter().all(|v| v["syncing"] == false),
            devices,
            sessions,
            ..Default::default()
        })
    }
    fn publish(&self, ctx: &WorkspaceContext, updates: &Value) -> Result<()> {
        self.check(ctx)?;
        if !matches!(ctx.principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        for frame in updates["owner"].as_array().ok_or(CoreError::Invalid)? {
            self.emit(frame.clone());
        }
        for target in updates["devices"].as_array().ok_or(CoreError::Invalid)? {
            let device = string(target, "deviceId")?;
            let frame = &target["frame"];
            if frame["type"] != "cli.team.config" || !frame["config"].is_object() {
                return Err(CoreError::Invalid);
            }
            let socket = self
                .links()?
                .get(device)
                .filter(|l| l.ready && l.cap.has("team"))
                .map(|l| l.socket);
            if let Some(socket) = socket {
                self.frame(device, socket, frame.clone())?
            }
        }
        Ok(())
    }
    fn git<'a>(&'a self, ctx: &'a WorkspaceContext, r: &'a Value) -> Reply<'a> {
        Box::pin(async move {
            let key = string(r, "key")?;
            let (device, reference) = split(key)?;
            let view = self.team_snapshot(ctx)?;
            let session = &view["sessions"][key];
            if session["synced"] != true || session["hidden"] == true || session["archived"] == true
            {
                return Err(CoreError::Forbidden);
            }
            let socket =
                Uuid::parse_str(string(session, "generation")?).map_err(|_| CoreError::Busy)?;
            self.query_op(device,socket,"git",json!({"action":"info","ref":reference,"actor":r["actor"],"baseRef":r["baseRef"],"fingerprint":r["fingerprint"]}),&self.call()).await
        })
    }
    fn perform<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        fence: &'a WriteFence,
        op: &'a Value,
    ) -> Reply<'a> {
        Box::pin(self.perform_team(ctx, fence, op))
    }
    fn perform_device<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        fence: &'a WriteFence,
        socket: Uuid,
        op: &'a Value,
    ) -> Reply<'a> {
        Box::pin(Hub::perform_device(self, ctx, fence, socket, op))
    }
    fn reconcile<'a>(&'a self, ctx: &'a WorkspaceContext, op: &'a Value) -> Reply<'a> {
        Box::pin(self.reconcile_team(ctx, op))
    }
}
