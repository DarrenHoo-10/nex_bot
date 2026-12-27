//! D25 owns the workbench and CLI generation. D24 uses that same hub
//! for operations, live command authorization and environment lookups.
use super::{
    domains::{
        cli_environment::{self as cli, dcp, stats},
        cli_sessions::{Environment, Extensions, Hub},
    },
    http, missing,
};
use core_domain::{
    Result,
    access::WorkspaceContext,
    domains::{cli_sessions::ExtensionReply, sync_push::Pending},
    ports::Call,
};
use core_store::postgres::{PgStore, PgWrite};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn install(state: http::AppState, job: WorkspaceContext) -> Result<http::AppState> {
    let disconnected = Arc::new(Disconnected);
    let hub = Hub::new(
        state.store()?.clone(),
        job,
        state.service()?,
        disconnected.clone(),
    )?;
    hub.bind(&state.service()?)?;
    let state = state.with_service(hub.clone()).with_service(cli::Services {
        executor: Arc::new(hub.clone()),
        sessions: Arc::new(Environment {
            hub: hub.clone(),
            audit: disconnected.clone(),
        }),
        flows: Default::default(),
        stats: None,
        identity: disconnected.clone(),
        audit: disconnected,
    });
    // Add providers here only after their services are installed.
    let router = dcp::Router::new(Arc::new(hub), Default::default());
    Ok(state.with_service(router))
}

// The gateway has no CLI socket reader until D04 can confirm sink writes.
// Keep external operations and uninstalled team hooks closed at this boundary.
struct Disconnected;
fn unavailable<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(missing("D25 cli_sessions / D04 delivery / D23 teams")) })
}
impl Extensions for Disconnected {
    fn wake<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        unavailable()
    }
    fn turn<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Pending<'a, ()> {
        unavailable()
    }
    fn workers<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a [String],
        _: bool,
    ) -> Pending<'a, Vec<String>> {
        unavailable()
    }
    fn lifecycle<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Pending<'a, ()> {
        unavailable()
    }
    fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
        unavailable()
    }
    fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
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
