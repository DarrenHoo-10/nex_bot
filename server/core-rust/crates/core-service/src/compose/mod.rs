//! One workspace per process. There is no default account or implicit job grant.
mod adapters;
mod attachments;
mod channels;
mod connectors;
pub use channels::{ChannelKeys, Shared};
pub mod admission;
mod legacy;
#[cfg(test)]
mod regression;
#[cfg(test)]
mod routing;
mod runtime;
mod summary;
mod teams;
pub mod tools;
pub use legacy::{LEGACY, workspace_paths, workspace_routes};
mod bot_lifecycle;
mod bridge;
mod cli;
mod devices;
mod external;
mod feishu_interaction;
mod group_dispatch;
mod group_views;
mod models;
pub mod push;
mod push_channels;
mod push_payloads;
#[cfg(all(test, feature = "compose-fixtures"))]
mod restart;
mod vault;
mod wecom;
mod wecom_live;
use crate::{
    domains::{
        self,
        identity::{EdgeEndpoint, WorkspaceAuth},
    },
    http,
};
use core_domain::{
    CoreError, Result,
    access::{Grant, GrantVerifier, Principal, Verification, WorkspaceContext},
    domains::{
        identity::{Key, envelope, random},
        vault::VaultKey,
    },
    legacy_crypto::WorkspaceCipher,
    ports::{Authorize, Call},
};
use core_store::postgres::{Permit, PgStore};
use core_wire::{
    internal::{RouteTarget, Target},
    public::RouteId,
};
use serde::Deserialize;
use std::{collections::HashMap, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct Settings {
    pub protection: core_store::domains::identity::protection::ProtectionLog,
    pub auth: WorkspaceAuth,
    pub bridge: Key,
    pub public_core: String,
    pub workspace_core: String,
    pub origin: String,
    pub cipher: WorkspaceCipher,
    pub files_key: WorkspaceCipher,
    pub channel_keys: ChannelKeys,
    pub shared_feishu: Option<Shared>,
    pub apple: Option<push::Apple>,
    pub collector: Option<domains::cli_environment::stats::Client>,
    pub vault: VaultKey,
}
pub struct Application {
    pub state: Arc<http::AppState>,
    pub router: axum::Router,
}
const fn jobs(apple: bool, finance: bool) -> [&'static [http::jobs::Job]; 21] {
    [
        if apple {
            domains::sync_push::JOBS
        } else {
            domains::sync_push::JOBS.split_at(1).0
        },
        domains::identity::JOBS,
        domains::dictation::JOBS,
        domains::devices::JOBS.split_at(1).0,
        domains::devices::JOBS.split_at(2).1,
        domains::models::JOBS,
        domains::conversations::JOBS,
        domains::runtime::JOBS,
        domains::approvals::JOBS.split_at(1).0,
        domains::jobs::JOBS,
        domains::routines::JOBS,
        domains::vault::JOBS,
        domains::connectors::JOBS,
        domains::external_bots::JOBS,
        domains::teams::JOBS,
        domains::feishu::JOBS,
        domains::wecom::JOBS,
        domains::groups::JOBS,
        domains::cli_environment::JOBS,
        domains::cli_sessions::QUEUE_JOBS,
        if finance { domains::finance::JOBS } else { &[] },
    ]
}
const JOBS: &[&[http::jobs::Job]] = &jobs(false, false);
const APPLE_JOBS: &[&[http::jobs::Job]] = &jobs(true, false);
const FINANCE_JOBS: &[&[http::jobs::Job]] = &jobs(false, true);
const BOTH_JOBS: &[&[http::jobs::Job]] = &jobs(true, true);
// Check the services used by enabled routes and jobs before opening the writer.
// Stock and push have their own conditional registries. The D27 routes remain
// explicitly unavailable until their memory provider is installed.
fn verify_services(state: &http::AppState) -> io::Result<()> {
    use domains::*;
    state.require::<sync_push::Sync>()?;
    state.require::<http::jobs::Authorization>()?;
    state.require::<identity::Publisher>()?;
    state.require::<identity::ChangeReceiver>()?;
    state.require::<identity::Avatars>()?;
    state.require::<core_store::domains::identity::protection::ProtectionLog>()?;
    state.require::<devices::Gateway>()?;
    state.require::<dictation::Dictation>()?;
    state.require::<bots::Bots>()?;
    state.require::<conversations::Links>()?;
    state.require::<domains::runtime::Engine>()?;
    state.require::<approvals::Execution>()?;
    state.require::<approvals::SettingsModel>()?;
    state.require::<todos::Services>()?;
    state.require::<routines::Services>()?;
    state.require::<domains::jobs::Services>()?;
    state.require::<groups::Groups>()?;
    state.require::<attachments::Files>()?;
    state.require::<domains::models::Models>()?;
    state.require::<VaultKey>()?;
    state.require::<core_domain::domains::vault::Identity>()?;
    state.require::<domains::vault::Wakeups>()?;
    state.require::<domains::connectors::Connectors>()?;
    state.require::<feishu::Feishu>()?;
    state.require::<domains::wecom::Wecom>()?;
    state.require::<external_bots::External>()?;
    state.require::<domains::teams::Teams>()?;
    state.require::<domains::teams::BotTeams>()?;
    state.require::<domains::teams::TeamLogins>()?;
    state.require::<cli_environment::Services>()?;
    state.require::<cli_environment::dcp::Router>()?;
    state.require::<cli_sessions::Hub>()?;
    state.require::<Arc<tools::Registry>>()
}

#[cfg(test)]
#[test]
fn missing_workspace_dependency_names_the_service_before_serving() {
    let state = http::AppState::locked(CancellationToken::new());
    let error = verify_services(&state).unwrap_err();
    assert!(error.to_string().contains("sync_push::Sync"));
}

impl Application {
    #[cfg(feature = "compose-fixtures")]
    pub async fn serve(self, listener: tokio::net::TcpListener) -> io::Result<()> {
        if !admission::endpoint(listener.local_addr()?) {
            return Err(io::Error::other("workspace requires loopback"));
        }
        self.serve_bound(listener).await
    }

    async fn bind(self, addr: SocketAddr) -> io::Result<()> {
        #[cfg(unix)]
        if std::env::var_os("CORE_SERVICE_SOCKET").is_some() {
            let (listener, _socket) = http::private_socket::bind("CORE_SERVICE_SOCKET").await?;
            return self.serve_bound(listener).await;
        }
        self.serve_bound(tokio::net::TcpListener::bind(addr).await?)
            .await
    }

    async fn serve_bound<L>(self, listener: L) -> io::Result<()>
    where
        L: axum::serve::Listener,
        L::Addr: std::fmt::Debug,
    {
        verify_services(&self.state)?;
        let server = http::serve(listener, self.router, self.state.shutdown.clone());
        let apple = self
            .state
            .service::<domains::sync_push::Sync>()
            .map_err(|_| io::Error::other("missing sync service"))?
            .push
            .is_some();
        let finance = self
            .state
            .optional_service::<domains::finance::Finance>()
            .is_some();
        let registry = match (apple, finance) {
            (true, true) => BOTH_JOBS,
            (true, false) => APPLE_JOBS,
            (false, true) => FINANCE_JOBS,
            (false, false) => JOBS,
        };
        http::supervise_with(&self.state, registry, server).await
    }
}

struct JobGrant {
    key: Key,
    target: RouteTarget,
    epoch: u64,
}
impl GrantVerifier for JobGrant {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> Result<Grant> {
        self.key.verify(
            v.signed,
            v.envelope,
            self.target,
            self.epoch,
            "/workspace/jobs",
        )?;
        Ok(v.grant(
            self.target,
            Principal::Job("workspace".into()),
            ["device.wake".to_owned()].into(),
            self.epoch,
            None,
        ))
    }
}
async fn job_context(auth: &WorkspaceAuth) -> Result<WorkspaceContext> {
    let local = JobGrant {
        key: Key::new(&random::<32>()?)?,
        target: RouteTarget {
            wid: auth.wid,
            target: Target::Workspace,
        },
        epoch: auth.epoch,
    };
    let proof = local.key.sign(&envelope(
        local.target,
        auth.epoch,
        Uuid::new_v4(),
        None,
        "LOCAL /workspace/jobs".into(),
        "/workspace/jobs",
    )?)?;
    local
        .check(
            proof.signed(),
            "LOCAL",
            RouteId("/workspace/jobs"),
            &Call {
                deadline: tokio::time::Instant::now() + Duration::from_secs(5),
                cancel: Default::default(),
            },
        )
        .await
}

pub(super) fn missing(domain: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 503,
        message: format!("{domain} 服务不可用").into(),
        code: Some("domain_unavailable"),
    }
}

fn disable_route(map: &mut http::UnavailableRoutes, path: &'static str, why: &'static str) {
    use axum::http::Method;
    // HEAD inherits GET. Service installation can enable a subset of the
    // methods without enabling any other handler at the same template.
    for method in [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        Method::CONNECT,
    ] {
        map.insert((method, path), why);
    }
}

fn unavailable() -> http::UnavailableRoutes {
    use axum::http::Method;
    use domains::*;
    let mut map = HashMap::new();
    for (routes, why) in [
        (finance::ROUTES, "D21 finance / Stock"),
        (domains::wecom::ROUTES, "D20 wecom / D07 D08"),
        (cli_sessions::ROUTES, "D25 cli_sessions / D04 delivery"),
        (
            cli_environment::ROUTES,
            "D24 cli_environment / D25 sessions",
        ),
    ] {
        for r in routes {
            disable_route(&mut map, r.path(), why);
        }
    }
    disable_route(
        &mut map,
        "/api/cli-agents/auto-approval",
        "D09 automatic review / D15",
    );
    // Reads backed by a live Hub are available before the confirmed
    // command writer. Keep device mutations closed until that writer lands.
    for route in cli_environment::ROUTES {
        map.remove(&(Method::GET, route.path()));
    }
    for path in [
        "/api/cli-agents/stream",
        "/api/cli-agents/timeline",
        "/api/wecom",
        "/api/agents/finance",
        "/api/finance/models",
        "/api/finance/aliases",
        "/api/finance/alias",
        "/api/finance/alias/context",
        "/api/cli-agents",
        "/api/cli-agents/accounts",
        "/api/cli-agents/worktrees",
        "/api/agents/topics",
        "/api/agents/tasks",
        "/api/cli-agents/auto-approval/history",
        "/api/cli-agents/auto-approval",
        "/api/todos",
        "/dcp/v1/connect",
    ] {
        map.remove(&(Method::GET, path));
    }
    for path in [
        "/api/cli-agents/start",
        "/api/cli-agents/send",
        "/api/cli-agents/interrupt",
        "/api/cli-agents/answer",
    ] {
        map.remove(&(Method::POST, path));
    }
    map.remove(&(Method::POST, "/api/wecom/toggle"));
    // Lifecycle work requires a complete cleanup and object ownership graph.
    for path in [
        "/api/bots/lifecycle/preview",
        "/api/bots/lifecycle/execute",
        "/api/bots/lifecycle/recheck",
    ] {
        map.insert((Method::POST, path), "D06 lifecycle / D27 memory");
    }
    for path in [
        "/api/cli-agents/worktrees",
        "/api/cli-agents/worktrees/rename",
        "/api/cli-agents/worktrees/delete",
    ] {
        map.remove(&(Method::POST, path));
    }
    // These operations use D25's own stored data. They require neither a
    // device command nor an automation lease.
    for path in [
        "/api/cli-agents/dispatch-defaults",
        "/api/cli-agents/supervision",
        "/api/cli-agents/pause",
        "/api/cli-agents/next-step/settings",
    ] {
        for method in [Method::GET, Method::PUT] {
            map.remove(&(method, path));
        }
    }
    for path in [
        "/api/cli-agents/requests",
        "/api/cli-agents/queue",
        "/api/cli-agents/send-receipt",
        "/api/cli-agents/notes",
    ] {
        map.remove(&(Method::GET, path));
    }
    for path in [
        "/api/cli-agents/seen",
        "/api/cli-agents/hide",
        "/api/cli-agents/sessions/rename",
        "/api/cli-agents/sessions/reorder",
        "/api/cli-agents/notes",
        "/api/cli-agents/notes/update",
        "/api/cli-agents/notes/delete",
    ] {
        map.remove(&(Method::POST, path));
    }
    for path in ["/api/bots/dispatches/accept", "/api/bots/dispatches/cancel"] {
        map.remove(&(Method::POST, path));
    }
    map.remove(&(Method::POST, "/api/bots/collaborations/decide"));
    // With no APNs configuration D03 returns the legacy disabled
    // response. Never advertise active delivery without the global directory
    // and the notification sources needed to recheck each payload.
    if std::env::var_os("NEXBOT_APNS_TOPIC").is_some() {
        for path in ["/api/client/push/register", "/api/client/push/unregister"] {
            map.insert((Method::POST, path), "D03 APNs / D07 D08 D25 notifications");
        }
    }
    // In account-workspace mode D04 rejects local node configuration
    // before opening an outbox transaction (hostDevice=false).
    for path in [
        "/api/devices/claim",
        "/api/devices/clean-offline",
        "/api/devices/nexbot/status",
        "/api/devices/nexbot/upgrade",
    ] {
        map.insert((Method::POST, path), "D04 device claim / release directory");
    }
    for path in ["/api/devices/hold-status", "/api/computer/stream"] {
        map.insert((Method::GET, path), "D04 devices / D08 runtime");
    }
    map
}
// Only the integration fixture supplies an already seeded store. An
// unclaimed or swapped fixture must fail its normal, fenced read here.
#[cfg(feature = "compose-fixtures")]
pub async fn assemble(
    store: PgStore,
    settings: Settings,
    shutdown: CancellationToken,
) -> Result<Application> {
    use core_store::Store;
    let job = job_context(&settings.auth).await?;
    store
        .read(&job)
        .await?
        .sync_head(
            &settings.public_core,
            &settings.workspace_core,
            core_domain::domains::sync_push::now_ms(),
        )
        .await?;
    compose(store, settings, shutdown).await
}

async fn compose(
    store: PgStore,
    settings: Settings,
    shutdown: CancellationToken,
) -> Result<Application> {
    let Settings {
        protection,
        auth,
        bridge,
        public_core,
        workspace_core,
        origin,
        cipher,
        files_key,
        channel_keys,
        shared_feishu,
        apple,
        collector,
        vault,
    } = settings;
    let local = match &auth.endpoint {
        EdgeEndpoint::Loopback(addr) => admission::endpoint(*addr),
        #[cfg(unix)]
        EdgeEndpoint::Unix(path) => path.is_absolute(),
    };
    if !local
        || !admission::origin(&origin)
        || auth.wid.is_nil()
        || public_core.is_empty()
        || workspace_core.is_empty()
        || auth.epoch == 0
        || auth.incoming.same_as(&auth.outgoing)
        || bridge.same_as(&auth.incoming)
        || bridge.same_as(&auth.outgoing)
    {
        return Err(CoreError::Invalid);
    }
    let job = job_context(&auth).await?;
    let auth = Arc::new(auth);
    let owner = core_domain::domains::devices::Owner {
        workspace: "personal".into(),
        user: "local-owner".into(),
        core: workspace_core.clone(),
        public_core: public_core.clone(),
        host: None,
        nex_user: None,
    };
    let mut unavailable = unavailable();
    let stock = stock()?;
    if stock.is_some() {
        unavailable
            .retain(|(_, path), _| !domains::finance::ROUTES.iter().any(|r| r.path() == *path));
    }
    if apple.is_some() {
        for path in ["/api/client/push/register", "/api/client/push/unregister"] {
            unavailable.remove(&(axum::http::Method::POST, path));
        }
    }
    let placeholders: Vec<_> = legacy::missing_routes()
        .into_iter()
        .map(|(route, domain)| {
            disable_route(&mut unavailable, route.path(), domain);
            route
        })
        .collect();
    let missing: std::collections::BTreeSet<_> = unavailable.values().copied().collect();
    eprintln!(
        "W unavailable: {} / D09 Feishu approval / D27 memory",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    );
    let state = http::AppState::new(
        shutdown,
        http::Config {
            core_id: public_core.clone().into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        auth.clone(),
    )
    .with_service(cipher)
    .with_service(domains::teams::TeamLogins(Box::new(adapters::TeamOwner)));
    let allowed_private_model_hosts =
        core_domain::domains::models::network::allowed_private_hosts_from_env();
    let links = Arc::new(
        adapters::Links::new(auth.clone(), origin.clone(), state.service()?, store)?
            .with_allowed_private_model_hosts(allowed_private_model_hosts.clone()),
    );
    let mut files = links.files(files_key);
    files.objects = domains::attachments::oss::Oss::from_environment(&workspace_core)?;
    let state = runtime::install(
        state.with_service(vault),
        public_core,
        workspace_core.clone(),
        origin.clone(),
        links.clone(),
        allowed_private_model_hosts,
    )?;
    let mut sync = links.sync(workspace_core);
    let ports = state.service::<Arc<core_store::domains::runtime::bridge::Workspace>>()?;
    links
        .runtime
        .set(Arc::downgrade(&ports))
        .map_err(|_| CoreError::Conflict)?;
    let state = state.with_service(domains::teams::BotTeams(Box::new(teams::Inputs(
        ports.bridge(),
    ))));
    let delivery = Arc::new(cli::Delivery::default());
    let hub = cli::hub(&state, job.clone(), delivery.clone())?;
    let mut gateway = devices::gateway(owner, links.clone(), collector, delivery.clone());
    gateway.ports.cli = Some(Arc::new(hub.clone()));
    sync.push = apple.map(|apple| {
        apple.install(
            links.auth.clone(),
            gateway.ports.identity.clone(),
            job.clone(),
        )
    });
    let state = state
        .with_service(http::jobs::Authorization(job.clone()))
        .with_service(domains::identity::Publisher(links.auth.clone()))
        .with_service(domains::groups::Directory(|| {
            Box::<group_views::Directory>::default()
        }))
        .with_service(domains::approvals::SettingsModel(Box::new(
            (*links).clone(),
        )))
        .with_service(gateway)
        .with_service(sync)
        .with_service(domains::dictation::Dictation {
            permits: Default::default(),
            access: links.clone(),
            provider: domains::dictation::configured_provider(),
            account_workspaces: true,
        })
        .with_service(protection.clone())
        .with_service(links.bots(protection)?)
        .with_service(files)
        .with_service(domains::identity::Avatars(links.clone()))
        .with_unavailable(unavailable);
    let models = links.models(state.service()?);
    let state = state
        .with_service(links.model_channels.clone())
        .with_service(models);
    models::watch_summary_changes(&state, auth.wid, hub.clone())?;
    let state = channels::install(state, auth.clone(), channel_keys, shared_feishu, stock)
        .inspect_err(|_| eprintln!("W missing or invalid D19/D21 dependencies"))?;
    let state = vault::install(state, auth.clone())?;
    let state = connectors::install(state, origin.clone(), auth.clone())?;
    adapters::sync_state::install(&state, &hub, &links)?;
    let state = bridge::install(state, job.clone(), auth.clone())?;
    let state = external::install(state, origin)?;
    // D27 is deliberately not in candidate M. D26 must never fall back
    // to unfiltered reads from the legacy tables.
    let state = domains::library::Services::install(state, None);
    let state = cli::install(state, hub, auth)?;
    state.service::<Arc<tools::Registry>>()?.bind(&state)?;
    // D23/D24/D25 replace legacy placeholders. Preserve the same-site gate
    // before both their handlers and named dependency errors.
    let routes: Vec<_> = domains::REGISTRY
        .iter()
        .flat_map(|rs| rs.iter().copied())
        .map(wecom::local)
        .map(|route| {
            if domains::teams::ROUTES
                .iter()
                .chain(domains::cli_environment::ROUTES)
                .chain(domains::cli_sessions::ROUTES)
                .any(|r| r.path() == route.path())
            {
                route.csrf(http::Csrf::SameSite("Invalid request"))
            } else {
                route
            }
        })
        .collect();
    let router = http::router(&[&routes, &placeholders], state.clone()).merge(
        http::with_request_ids(bridge::router(state.clone(), job, bridge)),
    );
    let state = Arc::new(state);
    delivery.bind(&state)?;
    Ok(Application { state, router })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    core_id: String,
    workspace_core_id: String,
    origin: String,
    incoming: PathBuf,
    outgoing: PathBuf,
    bridge: PathBuf,
    workspace_key: PathBuf,
    protection: PathBuf,
    edge_internal: SocketAddr,
    shared_feishu: Option<Shared>,
    #[cfg(unix)]
    edge_internal_socket: Option<PathBuf>,
}
pub async fn start() -> io::Result<()> {
    let invalid = || io::Error::other("invalid workspace startup configuration");
    let file = std::env::var_os("CORE_SERVICE_CONFIG").ok_or_else(invalid)?;
    let c: Config = serde_json::from_slice(&std::fs::read(file)?).map_err(|_| invalid())?;
    let addr = http::listen_addr("CORE_SERVICE_ADDR", 8801)?;
    if !admission::endpoint(addr)
        || addr == c.edge_internal
        || !admission::origin(&c.origin)
        || c.wid.is_nil()
        || c.cut_id.is_nil()
        || c.cut_epoch == 0
        || !admission::endpoint(c.edge_internal)
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    admission::private_address("CORE_SERVICE_SOCKET", &[c.edge_internal_socket.as_deref()])
        .map_err(|_| invalid())?;
    let shutdown = CancellationToken::new();
    let permit = Permit {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        revoked: CancellationToken::new(),
    };
    let keys = |p: &PathBuf| admission::key(p).map(|v| v.0).map_err(|_| invalid());
    let incoming = keys(&c.incoming)?;
    let outgoing = keys(&c.outgoing)?;
    let bridge = keys(&c.bridge)?;
    let (master, root) = admission::key(&c.workspace_key).map_err(|_| invalid())?;
    if [&incoming, &outgoing, &bridge]
        .iter()
        .any(|k| master.same_as(k))
    {
        return Err(invalid());
    }
    let endpoint = EdgeEndpoint::Loopback(c.edge_internal);
    #[cfg(unix)]
    let endpoint = match c.edge_internal_socket {
        Some(path) if path.is_absolute() => EdgeEndpoint::Unix(path),
        Some(_) => return Err(invalid()),
        None => endpoint,
    };
    let store = admission::connect(
        "CORE_SERVICE_TEST_DATABASE_URL",
        permit,
        admission::Process::Workspace,
    )
    .await
    .map_err(|_| invalid())?;
    let app = compose(
        store.clone(),
        Settings {
            protection: core_store::domains::identity::protection::ProtectionLog::pending(
                &c.protection,
                c.cut_id,
                c.wid,
                false,
            )
            .map_err(|_| invalid())?,
            auth: WorkspaceAuth {
                store: store.clone(),
                wid: c.wid,
                epoch: c.cut_epoch,
                incoming,
                outgoing,
                endpoint,
            },
            bridge,
            public_core: c.core_id,
            workspace_core: c.workspace_core_id,
            origin: c.origin,
            cipher: WorkspaceCipher::from_root(&*root, None).map_err(|_| invalid())?,
            channel_keys: ChannelKeys::from_root(&*root).map_err(|_| invalid())?,
            shared_feishu: c.shared_feishu,
            files_key: WorkspaceCipher::from_root(&*root, None).map_err(|_| invalid())?,
            apple: push::from_environment(
                store,
                WorkspaceCipher::from_root(&*root, None).map_err(|_| invalid())?,
                WorkspaceCipher::from_root(&*root, None).map_err(|_| invalid())?,
                VaultKey::from_root(&*root, None).map_err(|_| invalid())?,
            ),
            collector: domains::cli_environment::stats::Client::from_env()
                .map_err(|_| invalid())?,
            vault: VaultKey::from_root(&*root, None).map_err(|_| invalid())?,
        },
        shutdown,
    )
    .await
    .map_err(|_| io::Error::other("workspace admission failed"))?;
    app.bind(addr).await
}

/// Same opt-in as the existing Stock client. An incomplete binding must fail
/// before acquiring a writer or running an exchange.
pub fn stock() -> Result<Option<core_domain::domains::finance::Stock>> {
    use core_domain::domains::finance::Stock;
    let key = |name: &str| std::env::var_os(format!("NEX_CORE_STOCK_{name}"));
    let names = ["URL", "TOKEN", "INSTANCE", "CORE_ID", "FEISHU_APP_ID"];
    if names.iter().all(|s| key(s).is_none()) {
        return Ok(None);
    }
    let read = |name: &str| {
        key(name)
            .and_then(|s| s.into_string().ok())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                eprintln!("D21 Stock requires NEX_CORE_STOCK_{name}");
                CoreError::MissingService
            })
    };
    let managed = key("FEISHU_APP_ID")
        .map(|_| read("FEISHU_APP_ID"))
        .transpose()?;
    Stock::new(
        &read("URL")?,
        read("TOKEN")?,
        read("INSTANCE")?,
        read("CORE_ID")?,
        managed,
    )
    .map(Some)
    .inspect_err(|_| eprintln!("D21 invalid Stock connection settings"))
}
