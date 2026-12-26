use super::{
    adapters::{Links, not_connected},
    domains::devices::{Gateway, Ports},
    missing,
};
use core_domain::{
    access::WorkspaceContext,
    domains::{devices::*, sync_push::Pending},
    ports::Call,
};
use core_store::postgres::{PgRead, PgWrite};
use core_wire::domains::devices::WakeInfo;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

pub(super) fn gateway(owner: Owner, links: Arc<Links>) -> Gateway {
    let blocked = Arc::new(Unavailable);
    Gateway::new(
        owner,
        Ports {
            identity: Arc::new(super::domains::identity::DeviceIdentity {
                auth: links.auth.clone(),
                local_node: false,
                platform: None,
            }),
            finance: blocked.clone(),
            runtime: blocked.clone(),
            views: blocked.clone(),
            wake: blocked.clone(),
            auxiliary: blocked.clone(),
            updates: blocked,
            cli: None,
        },
    )
}
// DCP must never acknowledge an execution or start an external effect
// without the corresponding owner. Only handshake and liveness are enabled.
struct Unavailable;
impl Runtime<PgWrite> for Unavailable {
    fn task_label<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        not_connected()
    }
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Operation> {
        not_connected()
    }
    fn masked<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: Value) -> Pending<'a, Value> {
        not_connected()
    }
    fn settle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptProof<'a>,
        _: &'a Value,
    ) -> Pending<'a, bool> {
        not_connected()
    }
    fn reviewed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptReview,
        _: Resolution,
    ) -> Pending<'a, ()> {
        not_connected()
    }
    fn unknown<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Pending<'a, ()> {
        not_connected()
    }
    fn retired<'a>(&'a self, _: &'a mut PgWrite, _: &'a ReceiptProof<'a>) -> Pending<'a, bool> {
        not_connected()
    }
}
impl Views<PgRead> for Unavailable {
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        not_connected()
    }
    fn hold<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: f64,
        _: f64,
    ) -> Pending<'a, Value> {
        not_connected()
    }
}
impl FinanceSessions<PgWrite> for Unavailable {
    fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        not_connected()
    }
}
impl Updates for Unavailable {
    fn offer<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: bool,
        _: &'a Call,
    ) -> Pending<'a, Option<Release>> {
        not_connected()
    }
}
impl WakePort<PgRead> for Unavailable {
    fn info<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a [String],
    ) -> Pending<'a, HashMap<String, WakeInfo>> {
        not_connected()
    }
    fn request<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, WakeAck> {
        not_connected()
    }
}
impl AuxiliaryPort for Unavailable {
    fn available(&self) -> core_domain::Result<()> {
        // Report DCP not_configured before registering any outbox operation.
        Err(missing("D04 auxiliary"))
    }
    fn directory_applied<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        not_connected()
    }
    fn perform<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Auxiliary,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        not_connected()
    }
}
