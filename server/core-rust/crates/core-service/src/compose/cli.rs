//! D24 owns persisted account and worktree views. D25 owns the connected
//! sockets, permission prompts and session queue. Keep those operations
//! closed until D25 can supply the authenticated link generation.
use super::{
    domains::cli_environment::{self as cli, dcp, stats},
    http, missing,
};
use core_domain::{
    access::WorkspaceContext,
    domains::cli_environment::{Operation, Pending, calls, sessions::*},
    ports::Call,
};
use core_store::postgres::{PgRead, PgStore, PgWrite};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn install(state: http::AppState) -> http::AppState {
    let disconnected = Arc::new(Disconnected);
    let state = state.with_service(cli::Services {
        executor: disconnected.clone(),
        sessions: disconnected.clone(),
        flows: Default::default(),
        stats: None,
        identity: disconnected.clone(),
        audit: disconnected.clone(),
    });
    // Register providers only after their own services and permission
    // handlers are installed. D04 has no CLI socket reader without D25.
    let router = dcp::Router::new(disconnected, Default::default());
    state.with_service(router)
}

struct Disconnected;
fn unavailable<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(missing("D25 cli_sessions")) })
}
impl Executor for Disconnected {
    fn link(&self, _: Uuid, _: &str) -> Option<Link> {
        // No authenticated CLI link can be established in this process.
        None
    }
    fn op<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: Uuid,
        _: Uuid,
        _: Operation<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        unavailable()
    }
    fn receipt<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
        _: Uuid,
        _: &'a Call,
    ) -> Pending<'a, ReceiptStatus> {
        unavailable()
    }
    fn publish(&self, _: Uuid, _: &str, _: Value) {
        eprintln!("ERROR: D25 publication unavailable");
    }
    fn capability(&self, _: Uuid, _: &str, _: Uuid, _: Value) {
        eprintln!("ERROR: D25 capability update unavailable");
    }
}
impl Sessions<PgRead, PgWrite> for Disconnected {
    fn referenced<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, bool> {
        unavailable()
    }
    fn cwd<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Pending<'a, Option<String>> {
        unavailable()
    }
    fn parent<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Parent> {
        unavailable()
    }
    fn branch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Parent,
        _: Branch<'a>,
        _: String,
    ) -> Pending<'a, Value> {
        unavailable()
    }
    fn apply<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: SwitchRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, Switched> {
        unavailable()
    }
    fn materialize<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: TerminalRequest<'a>,
        _: &'a Call,
    ) -> Pending<'a, Value> {
        unavailable()
    }
}
impl calls::LiveSessions for Disconnected {
    fn confirm<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a calls::Live,
        _: calls::Confirmation<'a>,
        _: &'a Call,
    ) -> Pending<'a, bool> {
        unavailable()
    }
    fn lookup<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: Uuid,
    ) -> Pending<'a, Option<calls::Live>> {
        unavailable()
    }
}
impl stats::Identity for Disconnected {
    fn owner<'a>(
        &'a self,
        _: &'a PgStore,
        _: &'a WorkspaceContext,
        _: &'a Call,
    ) -> Pending<'a, Option<stats::Owner>> {
        Box::pin(async { Err(missing("D02 stats binding / D04 device directory")) })
    }
}
impl cli::Audit for Disconnected {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(missing("D08 audit")) })
    }
}
