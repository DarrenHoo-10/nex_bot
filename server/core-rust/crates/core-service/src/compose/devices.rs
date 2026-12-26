use super::{
    adapters::Links,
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
            identity: links,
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
impl Identity for Links {
    fn owner<'a>(&'a self, ctx: &'a WorkspaceContext, call: &'a Call) -> Pending<'a, Login> {
        Box::pin(async move {
            super::adapters::owner(ctx)?;
            self.auth.recheck(ctx, call).await?;
            // G has not supplied the client name, installation or bearer proof.
            Err(missing("D02 device session"))
        })
    }
    fn phone_active<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        blocked("D02 phone session")
    }
}
// DCP must never acknowledge an execution or start an external effect
// without the corresponding owner. Only handshake and liveness are enabled.
struct Unavailable;
fn blocked<'a, T: Send + 'a>(reason: &'static str) -> Pending<'a, T> {
    Box::pin(async move { Err(missing(reason)) })
}
impl Runtime<PgWrite> for Unavailable {
    fn task_label<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        blocked("D08 tasks")
    }
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Operation> {
        blocked("D08 tools")
    }
    fn masked<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: Value) -> Pending<'a, Value> {
        blocked("D08 tools")
    }
    fn settle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptProof<'a>,
        _: &'a Value,
    ) -> Pending<'a, bool> {
        blocked("D08 tools")
    }
    fn reviewed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a ReceiptReview,
        _: Resolution,
    ) -> Pending<'a, ()> {
        blocked("D08 tools")
    }
    fn unknown<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Pending<'a, ()> {
        blocked("D08 tools")
    }
    fn retired<'a>(&'a self, _: &'a mut PgWrite, _: &'a ReceiptProof<'a>) -> Pending<'a, bool> {
        blocked("D08 tools")
    }
}
impl Views<PgRead> for Unavailable {
    fn preview<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Preview> {
        blocked("D08 preview")
    }
    fn hold<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a str,
        _: Option<&'a str>,
        _: f64,
        _: f64,
    ) -> Pending<'a, Value> {
        blocked("D22 hold")
    }
}
impl FinanceSessions<PgWrite> for Unavailable {
    fn has_session<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        blocked("D21 finance")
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
        blocked("D01 updates")
    }
}
impl WakePort<PgRead> for Unavailable {
    fn info<'a>(
        &'a self,
        _: &'a mut PgRead,
        _: &'a [String],
    ) -> Pending<'a, HashMap<String, WakeInfo>> {
        blocked("D22 wake")
    }
    fn request<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, WakeAck> {
        blocked("D22 wake")
    }
}
impl AuxiliaryPort for Unavailable {
    fn available(&self) -> core_domain::Result<()> {
        Err(missing("D04 auxiliary"))
    }
    fn directory_applied<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        blocked("D02 directory")
    }
    fn perform<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Auxiliary,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        blocked("D04 auxiliary")
    }
}
