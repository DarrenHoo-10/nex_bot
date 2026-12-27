//! D25 owns the workbench and CLI generation. D24 uses that same hub
//! for operations, live command authorization and environment lookups.
use super::{
    WorkspaceAuth, domains,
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
use core_store::{domains::cli_environment::StatsBinding, postgres::PgWrite};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn hub(state: &http::AppState, job: WorkspaceContext) -> Result<Hub> {
    let store = state.store()?.clone();
    let cipher = state.service()?;
    let transport = Arc::new(Delivery);
    if let Some(bots) = state.optional_service::<domains::teams::BotTeams>() {
        Hub::with_teams(store, job, cipher, transport, bots)
    } else {
        Hub::new(store, job, cipher, transport)
    }
}

pub(super) fn install(
    state: http::AppState,
    hub: Hub,
    auth: Arc<WorkspaceAuth>,
) -> Result<http::AppState> {
    let gateway = state.service::<domains::devices::Gateway>()?;
    hub.bind(&gateway)?;
    let audit = Arc::new(domains::runtime::Audit);
    let state = state.with_service(hub.clone()).with_service(cli::Services {
        executor: Arc::new(hub.clone()),
        sessions: Arc::new(Environment {
            hub: hub.clone(),
            audit: audit.clone(),
        }),
        flows: Default::default(),
        stats: stats::Client::from_env()?,
        identity: Arc::new(stats::GatewayIdentity {
            directory: Arc::new(Directory { auth, gateway }),
        }),
        audit,
    });
    let mut router = dcp::Router::new(Arc::new(hub), Default::default());
    if state
        .optional_service::<domains::library::Services>()
        .is_some()
    {
        domains::library::register_commands(&state, &mut router)?;
    }
    Ok(state.with_service(router))
}

struct Directory {
    auth: Arc<WorkspaceAuth>,
    gateway: Arc<domains::devices::Gateway>,
}
impl stats::Directory for Directory {
    fn binding<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        call: &'a Call,
    ) -> Pending<'a, Option<StatsBinding>> {
        Box::pin(async move {
            super::adapters::owner(ctx)?;
            self.auth.recheck(ctx, call).await?;
            let value = self.auth.collector_owner(call).await?;
            Ok(value.map(|row| StatsBinding {
                wid: self.auth.wid,
                user: self.gateway.owner.user.clone(),
                workspace: self.gateway.owner.workspace.clone(),
                subject: row.subject,
                display: row.display,
            }))
        })
    }
    fn online(&self, wid: Uuid, device: &str, socket: Uuid) -> bool {
        self.auth.wid == wid && self.gateway.live_connection(device, socket)
    }
}

// D04's current sender only confirms queue admission. Until the confirmed
// writer is available, never start a command that needs a delivery receipt.
struct Delivery;
fn unavailable<'a, T: Send + 'a>() -> Pending<'a, T> {
    Box::pin(async { Err(missing("D25 cli_sessions / D04 delivery / D23 teams")) })
}
impl Extensions for Delivery {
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
