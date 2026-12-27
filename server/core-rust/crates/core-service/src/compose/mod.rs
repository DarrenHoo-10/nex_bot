//! One workspace per process. There is no default account or implicit job grant.
mod adapters;
pub mod admission;
mod legacy;
#[cfg(test)]
mod routing;
pub use legacy::{LEGACY, workspace_paths, workspace_routes};
mod bridge;
mod cli;
mod connector_views;
mod devices;
mod group_views;
pub mod push;
#[cfg(all(test, feature = "compose-fixtures"))]
mod restart;
mod tasks;
mod wecom;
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
    pub apple: Option<push::Apple>,
    pub collector: Option<domains::cli_environment::stats::Client>,
    pub vault: VaultKey,
}
pub struct Application {
    pub state: http::AppState,
    pub router: axum::Router,
}
const fn jobs(apple: bool) -> [&'static [http::jobs::Job]; 5] {
    [
        if apple {
            domains::sync_push::JOBS
        } else {
            domains::sync_push::JOBS.split_at(1).0
        },
        domains::identity::JOBS,
        domains::dictation::JOBS,
        domains::devices::JOBS.split_at(1).0,
        domains::models::JOBS,
    ]
}
const JOBS: &[&[http::jobs::Job]] = &jobs(false);
const APPLE_JOBS: &[&[http::jobs::Job]] = &jobs(true);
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
        let server = http::serve(listener, self.router, self.state.shutdown.clone());
        let registry = if self
            .state
            .service::<domains::sync_push::Sync>()
            .map_err(|_| io::Error::other("missing sync service"))?
            .push
            .is_some()
        {
            APPLE_JOBS
        } else {
            JOBS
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
            Default::default(),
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
        (conversations::ROUTES, "D07 conversations / D08 runtime"),
        (approvals::ROUTES, "D09 approvals / D08 runtime"),
        (todos::ROUTES, "D10 todos / D08 audit"),
        (routines::ROUTES, "D11 routines / D08 runtime"),
        (jobs::ROUTES, "D12 jobs / D08 runtime"),
        (groups::ROUTES, "D13 groups / D08 runtime"),
        (connectors::ROUTES, "D17 connectors / D08 audit / provider"),
        (finance::ROUTES, "D21 finance / Stock"),
        (domains::wecom::ROUTES, "D20 wecom / D07 D08"),
        (external_bots::ROUTES, "D22 external_bots"),
        (teams::ROUTES, "D23 teams / D25 cli_sessions"),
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
    for path in [
        "/api/wecom",
        "/api/agents/finance",
        "/api/finance/models",
        "/api/finance/aliases",
        "/api/finance/alias",
        "/api/finance/alias/context",
        "/api/cli-agents/accounts",
        "/api/cli-agents/worktrees",
        "/api/agents/topics",
        "/api/agents/tasks",
        "/api/cli-agents/auto-approval/history",
        "/api/todos",
        "/api/cli-agents",
        "/api/connectors/oauth/status",
        "/api/jobs/detail",
        "/api/jobs/history",
        "/api/routines/occurrence",
        "/api/cli-agents/auto-approval",
        "/dcp/v1/connect",
    ] {
        map.remove(&(Method::GET, path));
    }
    // Fill decisions enqueue a D08 task wakeup. Viewing and editing an
    // existing item, including a single-use reveal, only require D16.
    for path in [
        "/api/secret-requests/{id}/submit",
        "/api/secret-requests/{id}/dismiss",
    ] {
        map.insert((Method::POST, path), "D16 vault / D08 wakeups");
    }
    // These D17 commands finish locally under the D02 session projection.
    // No OAuth start, monitor job, test, revocation or provider I/O is registered.
    for path in [
        "/api/connector-monitors/list",
        "/api/connectors/oauth/cancel",
        "/api/connectors/grant",
        "/api/connectors/toggle",
    ] {
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            map.remove(&(method, path));
        }
    }
    for path in [
        "/api/groups/list",
        "/api/groups/get",
        "/api/groups/defaults",
        "/api/groups/history",
        "/api/groups/search",
        "/api/groups/file",
    ] {
        map.remove(&(Method::POST, path));
    }
    map.remove(&(Method::POST, "/api/todos/daily-panel"));
    map.remove(&(Method::POST, "/api/wecom/toggle"));
    // Only directory reads, limits, image selection and the operator
    // confirmation path are independent of D08 audit / D25 summaries.
    for path in [
        "/api/config",
        "/api/connections/save",
        "/api/connections/default",
        "/api/connections/remove",
        "/api/connections/model",
        "/api/models/visibility",
    ] {
        disable_route(&mut map, path, "D15 models / D08 audit / D25 summaries");
    }
    disable_route(&mut map, "/api/bots/archive", "D06 lifecycle / D08 D14");
    // Lifecycle work requires a complete cleanup and object ownership graph.
    for path in [
        "/api/bots/lifecycle/preview",
        "/api/bots/lifecycle/execute",
        "/api/bots/lifecycle/recheck",
    ] {
        map.insert((Method::POST, path), "D06 lifecycle / D08 D14");
    }
    for path in [
        "/api/cli-agents/worktrees",
        "/api/cli-agents/worktrees/rename",
        "/api/cli-agents/worktrees/delete",
        "/api/cli-agents/harnesses/close",
    ] {
        map.insert((Method::POST, path), "D24 cli_environment / D08 audit");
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
    // Accept/cancel are fully transactional D23 operations. Stopping a
    // session needs D25 delivery. A Bot answer requires D08 and D13.
    for path in ["/api/bots/dispatches/accept", "/api/bots/dispatches/cancel"] {
        map.remove(&(Method::POST, path));
    }
    map.insert(
        (Method::POST, "/api/bots/collaborations/decide"),
        "D23 teams / D08 D13",
    );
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
        "/api/devices/nexbot/status",
        "/api/devices/nexbot/upgrade",
    ] {
        map.insert((Method::POST, path), "D04 device claim / release directory");
    }
    map.insert(
        (Method::POST, "/api/devices/clean-offline"),
        "D04 devices / D08 runtime / D22 wake",
    );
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
        "W unavailable: {} / D03 state projections / D18-D21 / D23-D27",
        missing.into_iter().collect::<Vec<_>>().join(", ")
    );
    let state = http::AppState::new(
        shutdown,
        http::Config {
            core_id: public_core.into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        auth.clone(),
    )
    .with_service(cipher)
    .with_service(domains::teams::TeamLogins(Box::new(adapters::TeamOwner)));
    let state = state.with_service(connector_views::local(origin.clone()));
    let links = Arc::new(adapters::Links::new(auth, origin, state.service()?, store)?);
    let mut sync = links.sync(workspace_core);
    let gateway = devices::gateway(owner, links.clone(), collector);
    sync.push = apple.map(|apple| {
        apple.install(
            links.auth.clone(),
            gateway.ports.identity.clone(),
            job.clone(),
        )
    });
    let cancel = state.shutdown.clone();
    let state = state
        .with_service(http::jobs::Authorization(job.clone()))
        .with_service(domains::identity::Publisher(links.auth.clone()))
        .with_service(vault)
        .with_service(core_domain::domains::vault::Identity(Box::new(
            adapters::VaultSessions {
                links: links.clone(),
                shutdown: cancel,
            },
        )))
        .with_service(gateway)
        .with_service(sync)
        .with_service(domains::dictation::Dictation {
            permits: Default::default(),
            access: links.clone(),
            provider: domains::dictation::configured_provider(),
            account_workspaces: true,
        })
        .with_service(domains::routines::Occurrences(Box::new(
            tasks::PendingRuntime,
        )))
        .with_service(domains::jobs::JobViews(Box::new(tasks::PendingRuntime)))
        .with_service(domains::groups::Directory(|| {
            Box::<group_views::Directory>::default()
        }))
        .with_service(links.models())
        .with_service(domains::approvals::SettingsModel(Box::new(
            (*links).clone(),
        )))
        .with_service(links.bots(protection.clone())?)
        .with_service(http::OnActivated(Box::new(move || protection.activate())))
        .with_service(links.files(files_key))
        .with_service(domains::identity::Avatars(links))
        .with_unavailable(unavailable);
    let state = bridge::install(state, job.clone())?;
    let state = cli::install(state, job.clone())?;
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
            protection:
                core_store::domains::identity::protection::ProtectionLog::prepare_workspace(
                    &c.protection,
                    c.cut_id,
                    c.wid,
                )
                .map_err(|_| invalid())?,
            auth: WorkspaceAuth {
                store,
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
            files_key: WorkspaceCipher::from_root(&*root, None).map_err(|_| invalid())?,
            // Authoritative D07/D08 notification content is not installed yet.
            apple: None,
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
