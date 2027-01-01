//! D25 owns the workbench and CLI generation. D24 uses that same hub
//! for operations, live command authorization and environment lookups.
use super::{
    WorkspaceAuth, domains,
    domains::{
        cli_environment::{self as cli, dcp, stats},
        cli_sessions::{Environment, Extensions, Hub},
    },
    http,
};
use axum::extract::ws::Message;
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        cli_environment::calls::{Family, GroupScope},
        cli_sessions::{ExtensionReply, NexScope},
        sync_push::Pending,
    },
    ports::Call,
};
use core_store::{Store, domains::cli_environment::StatsBinding, postgres::PgRead};
use domains::devices::Gateway;
use serde_json::Value;
use std::sync::Arc;
use std::sync::{OnceLock, Weak};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn hub(
    state: &http::AppState,
    job: WorkspaceContext,
    transport: Arc<Delivery>,
) -> Result<Hub> {
    let store = state.store()?.clone();
    let cipher = state.service()?;
    Hub::with_teams(store, job, cipher, transport, state.service()?)
}

pub(super) fn install(
    state: http::AppState,
    hub: Hub,
    auth: Arc<WorkspaceAuth>,
    job: WorkspaceContext,
    network: core_domain::domains::models::network::Network,
    stats: Option<Arc<stats::Client>>,
) -> Result<http::AppState> {
    let gateway = state.service::<domains::devices::Gateway>()?;
    hub.bind(&gateway)?;
    if let Some(sync) = state.optional_service::<domains::sync_push::Sync>() {
        hub.bind_sync(&sync);
    }
    if let Some(vault) = state.optional_service::<core_domain::domains::vault::VaultKey>() {
        hub.bind_vault(vault);
    }
    hub.bind_nex_scope(Arc::new(Scope))?;
    let cipher = state.service::<core_domain::legacy_crypto::WorkspaceCipher>()?;
    let chat = state.service::<domains::conversations::Links>()?.0.clone();
    let workspace = state.service::<Arc<core_store::domains::runtime::bridge::Workspace>>()?;
    hub.bind_assistance(Arc::new(super::summary::translation::CliAssistance::new(
        state.store()?.clone(),
        job,
        cipher.clone(),
        network,
        chat,
        &workspace.workspace_core,
    )))?;
    let audit = Arc::new(domains::runtime::Audit);
    let turns = core_store::domains::cli_sessions::OrganizerTurns::new(cipher);
    let state = state.with_service(turns);
    let state = state
        .with_service(domains::teams::Teams(Box::new(hub.clone())))
        .with_service(hub.clone())
        .with_service(cli::Services {
            executor: Arc::new(hub.clone()),
            sessions: Arc::new(Environment {
                hub: hub.clone(),
                audit: audit.clone(),
            }),
            flows: Default::default(),
            stats,
            identity: Arc::new(stats::GatewayIdentity {
                directory: Arc::new(Directory { auth, gateway }),
            }),
            audit,
        });
    let mut router = dcp::Router::new(Arc::new(hub), Default::default());
    let external = state.service::<domains::external_bots::External>()?;
    router.providers.insert(
        Family::Todo,
        Arc::new(domains::todos::nex::NexTodos {
            store: state.store()?.clone(),
            origin: external.origin.clone(),
            channel: Box::new(Scope),
        }),
    );
    domains::library::register_commands(&state, &mut router)?;
    state.service::<domains::memory::Config>()?;
    if router
        .providers
        .insert(
            Family::Memory,
            Arc::new(domains::memory::MemoryCommands(state.clone())),
        )
        .is_some()
    {
        return Err(CoreError::Conflict);
    }
    super::vault::register_commands(&state, &mut router)?;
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

struct Scope;
impl NexScope<PgRead> for Scope {
    fn group<'a>(&'a self, tx: &'a mut PgRead, key: &'a str) -> Pending<'a, GroupScope> {
        Box::pin(tx.cli_group_scope(key))
    }
    fn project<'a>(
        &'a self,
        tx: &'a mut PgRead,
        device: &'a str,
        cwd: &'a str,
        repo_root: Option<&'a str>,
    ) -> Pending<'a, Option<String>> {
        Box::pin(tx.memory_project(cwd, repo_root, Some(device)))
    }
}
impl domains::todos::nex::Channel for Scope {
    fn source<'a>(
        &'a self,
        tx: &'a mut PgRead,
        id: &'a str,
    ) -> Pending<'a, Option<(Value, String)>> {
        Box::pin(tx.todo_channel_source(id))
    }
}

// The application owns both the gateway and hub. Keep the back edge weak.
#[derive(Default)]
pub(super) struct Delivery(OnceLock<Weak<http::AppState>>);
impl Delivery {
    pub(super) fn bind(&self, app: &Arc<http::AppState>) -> Result<()> {
        self.0
            .set(Arc::downgrade(app))
            .map_err(|_| CoreError::Conflict)
    }
    pub(super) fn app(&self) -> Result<Arc<http::AppState>> {
        self.0
            .get()
            .and_then(Weak::upgrade)
            .filter(|s| !s.shutdown.is_cancelled())
            .ok_or(CoreError::StaleFence)
    }
}
impl Extensions for Delivery {
    fn review_permission<'a>(
        &'a self,
        tx: &'a mut core_store::postgres::PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(self.queue_cli(tx, key, id))
    }
    fn wake<'a>(
        &'a self,
        ctx: &'a WorkspaceContext,
        source: &'a str,
        device: &'a str,
        call: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            let app = self.app()?;
            let fence = ctx.claim(app.store()?, call).await?;
            let result = Gateway::wake_for_cli(&app, ctx, &fence, source, device, call).await?;
            if !result.online {
                return Err(CoreError::Cli {
                    code: core_wire::public::CliErrorCode::DeviceOffline,
                    message: result.detail.into(),
                });
            }
            Ok(())
        })
    }
    fn handle<'a>(
        &'a self,
        device: &'a str,
        socket: Uuid,
        frame: Value,
    ) -> Pending<'a, ExtensionReply> {
        Box::pin(async move {
            let app = self.app()?;
            let gateway = app.service::<Gateway>()?;
            let (ctx, fence) = gateway.cli_identity(device, socket)?;
            let result = if frame["type"] == "cli.team.call" {
                let call: core_wire::domains::teams::TeamCall =
                    serde_json::from_value(frame).map_err(|_| CoreError::Invalid)?;
                if !call.valid() {
                    return Err(CoreError::Invalid);
                }
                // A peer message has no team, worker or delegation authority.
                // The device link supplies the sender. Do not create a run.
                if call.command == "message" {
                    let limit = Call {
                        deadline: Instant::now() + Duration::from_secs(300),
                        cancel: app.shutdown.child_token(),
                    };
                    let hub = app.service::<Hub>()?;
                    let reply = hub
                        .session_message(&ctx, device, socket, &call, &limit)
                        .await;
                    return Ok((reply, None));
                }
                let mut facts = app.service::<domains::teams::Teams>()?.0.snapshot(&ctx)?;
                let key = format!(
                    "{device}:{}",
                    call.r#ref.as_deref().ok_or(CoreError::Invalid)?
                );
                let session = facts.sessions.get(&key).ok_or(CoreError::Forbidden)?;
                // The hook attaches this proof on the authenticated device
                // connection. Keep it intact for D23's current binding check.
                if call.args.get("_teamBinding").is_some()
                    && (session["managed"] != true
                        || !facts.devices.iter().any(|d| {
                            d["id"] == device && d["team"] == true && d["teamResumeV1"] == true
                        }))
                {
                    return Err(CoreError::Forbidden);
                }
                if facts.generation != Some(socket)
                    || session["synced"] != true
                    || session["online"] != true
                    || session["hidden"] == true
                    || session["archived"] == true
                    || session["state"] == "stopped"
                {
                    return Err(CoreError::Forbidden);
                }
                facts.device = device.into();
                facts.key = key;
                facts.current_link = true;
                facts.active = true;
                facts.managed = session["managed"] == true;
                facts.cwd = session["cwd"].as_str().unwrap_or_default().into();
                facts.automation_paused = app.store()?.read(&ctx).await?.cli_paused().await?;
                let hub = app.service::<Hub>()?;
                hub.enrich_team_snapshot(&ctx, &call, &mut facts).await?;
                if !hub.link_current(device, socket) {
                    return Err(CoreError::Forbidden);
                }
                domains::teams::team_frame(&app, &ctx, &fence, &call, &facts).await
            } else {
                let call = Call {
                    deadline: Instant::now() + Duration::from_secs(300),
                    cancel: app.shutdown.child_token(),
                };
                dcp::receive(
                    dcp::Incoming {
                        state: &app,
                        ctx: &ctx,
                        fence: Some(&fence),
                        call: &call,
                        device,
                        socket,
                    },
                    &frame,
                )
                .await?
            };
            Ok((result, None))
        })
    }
    fn write_result<'a>(&'a self, device: &'a str, socket: Uuid, frame: Value) -> Pending<'a, ()> {
        Box::pin(async move {
            self.app()?
                .service::<Gateway>()?
                .cli_send_confirmed(device, socket, Message::Text(frame.to_string().into()))
                .await
        })
    }
}
