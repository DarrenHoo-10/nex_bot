//! Wire D23 to the same PgWrite used by D25. Only the socket and wake
//! transport are supplied externally. The back-reference must not own Hub.
use super::*;
use crate::domains::teams::BotTeams;
use core_domain::domains::teams::Snapshot;
use core_store::{ReadTx, postgres::PgRead};

struct Adapter {
    hub: OnceLock<Weak<Inner>>,
    cipher: Arc<WorkspaceCipher>,
    bots: Arc<BotTeams>,
    transport: Arc<dyn Extensions>,
}

impl Hub {
    pub fn with_teams(
        store: PgStore,
        job: WorkspaceContext,
        cipher: Arc<WorkspaceCipher>,
        transport: Arc<dyn Extensions>,
        bots: Arc<BotTeams>,
    ) -> Result<Self> {
        let adapter = Arc::new(Adapter {
            hub: OnceLock::new(),
            cipher: cipher.clone(),
            bots,
            transport,
        });
        let hub = Self::new(store, job, cipher, adapter.clone())?;
        adapter
            .hub
            .set(Arc::downgrade(&hub.0))
            .map_err(|_| CoreError::Conflict)?;
        hub.bind_teams(adapter)?;
        Ok(hub)
    }
}

impl TeamReceipts for Adapter {
    fn team_receipt_ready<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(tx.team_receipt_ready(op, id))
    }
    fn team_request_closed<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(tx.team_request_closed(key, id))
    }
}

impl TeamHooks for Adapter {
    fn team_device_config<'a>(&'a self, tx: &'a mut PgRead, d: &'a str) -> Pending<'a, Value> {
        Box::pin(tx.team_device_config(d))
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        intent: &'a Value,
        action: &'a Value,
        live: &'a Value,
    ) -> Pending<'a, ()> {
        Box::pin(tx.team_authorize(intent, action, live))
    }
    fn team_approval_held<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(tx.team_approval_held(key, id))
    }
    fn team_user_input<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str) -> Pending<'a, ()> {
        Box::pin(tx.team_user_input(key))
    }
    fn team_runs_snapshot<'a>(&'a self, tx: &'a mut PgRead) -> Pending<'a, Option<Vec<Value>>> {
        Box::pin(async move {
            let Some(hub) = self.hub.get().and_then(Weak::upgrade).map(Hub) else {
                return Ok(None);
            };
            let mut live = hub.team_snapshot(tx.context())?;
            let devices: Vec<Value> = serde_json::from_value(live["devices"].take())
                .map_err(|_| CoreError::Internal)?;
            let sessions = serde_json::from_value(live["sessions"].take())
                .map_err(|_| CoreError::Internal)?;
            let facts = Snapshot {
                synced: devices.iter().all(|v| v["syncing"] == false),
                devices,
                sessions,
                ..Default::default()
            };
            Ok(Some(tx.team_runs_list(&self.cipher, &facts).await?))
        })
    }
    fn team_request_created<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        req: &'a Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            let hub = Hub(self
                .hub
                .get()
                .and_then(Weak::upgrade)
                .ok_or(CoreError::MissingService)?);
            let live = hub.team_snapshot(tx.context())?;
            let facts = Snapshot {
                synced: live["sessions"][key]["synced"] == true,
                automation_paused: tx.cli_paused().await?,
                sessions: serde_json::from_value(live["sessions"].clone())
                    .map_err(|_| CoreError::Invalid)?,
                devices: serde_json::from_value(live["devices"].clone())
                    .map_err(|_| CoreError::Invalid)?,
                ..Default::default()
            };
            tx.team_route_request(&self.cipher, self.bots.0.as_ref(), &facts, key, req)
                .await
        })
    }
}

impl Extensions for Adapter {
    // Preserve the owner's D09 review decision before D23 can claim the card.
    fn review_permission<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        self.transport.review_permission(tx, key, id)
    }
    fn wake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: &'a str,
        d: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        self.transport.wake(ctx, source, d, call)
    }
    fn handle<'a>(&'a self, d: &'a str, socket: Uuid, v: Value) -> Pending<'a, ExtensionReply> {
        self.transport.handle(d, socket, v)
    }
    fn write_result<'a>(&'a self, d: &'a str, socket: Uuid, v: Value) -> Pending<'a, ()> {
        self.transport.write_result(d, socket, v)
    }
    fn turn<'a>(&'a self, tx: &'a mut PgWrite, key: &'a str, v: &'a Value) -> Pending<'a, ()> {
        Box::pin(tx.team_turn(&self.cipher, key, v))
    }
    fn workers<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        keys: &'a [String],
        delete: bool,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(tx.team_workers(keys, delete))
    }
    fn lifecycle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        action: &'a str,
        result: &'a Value,
    ) -> Pending<'a, ()> {
        Box::pin(tx.team_lifecycle(&self.cipher, action, result))
    }
}
