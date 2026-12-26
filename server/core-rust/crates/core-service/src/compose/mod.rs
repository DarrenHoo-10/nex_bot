//! One workspace per process. There is no default account or implicit job grant.
mod adapters;
mod bridge;
mod devices;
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
use core_store::{
    Store,
    postgres::{Permit, PgStore},
};
use core_wire::{
    internal::{RouteTarget, Target},
    public::RouteId,
};
use serde::Deserialize;
use std::{collections::HashMap, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub struct Settings {
    pub auth: WorkspaceAuth,
    pub bridge: Key,
    pub public_core: String,
    pub workspace_core: String,
    pub origin: String,
    pub cipher: Arc<WorkspaceCipher>,
    pub files_key: WorkspaceCipher,
    pub vault: VaultKey,
}
pub struct Application {
    pub state: http::AppState,
    pub router: axum::Router,
}
impl Application {
    pub async fn serve<L>(self, listener: L) -> io::Result<()>
    where
        L: axum::serve::Listener,
        L::Addr: std::fmt::Debug,
    {
        const JOBS: &[&[http::jobs::Job]] = &[
            domains::sync_push::JOBS.split_at(1).0,
            domains::models::JOBS,
        ];
        http::supervise_with(
            &self.state,
            JOBS,
            http::serve(listener, self.router, self.state.shutdown.clone()),
        )
        .await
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

fn unavailable() -> HashMap<&'static str, &'static str> {
    use domains::*;
    let mut map = HashMap::new();
    for (routes, why) in [
        (bots::ROUTES, "D06 bots / D08 audit"),
        (conversations::ROUTES, "D07 conversations / D08 runtime"),
        (approvals::ROUTES, "D09 approvals / D08 runtime"),
        (todos::ROUTES, "D10 todos / D08 audit"),
        (routines::ROUTES, "D11 routines / D08 runtime"),
        (jobs::ROUTES, "D12 jobs / D08 runtime"),
        (groups::ROUTES, "D13 groups / D08 runtime"),
        (attachments::ROUTES, "D14 attachments / D25 quota"),
        (models::ROUTES, "D15 models / D08 audit"),
        (devices::ROUTES, "D04 devices / D02 directory"),
        (dictation::ROUTES, "D05 dictation"),
        (vault::ROUTES, "D16 vault"),
        (connectors::ROUTES, "D17 connectors"),
        (external_bots::ROUTES, "D22 external_bots"),
        (cli_environment::ROUTES, "D24 cli_environment"),
    ] {
        for r in routes {
            map.insert(r.path(), why);
        }
    }
    for path in [
        "/api/agents/skills",
        "/api/bots/avatars/{id}",
        "/api/bots/lifecycle/operations/{id}",
        "/api/agents/topics",
        "/api/agents/tasks",
        "/api/cli-agents/auto-approval/history",
        "/api/todos",
        "/api/todos/daily-panel",
        "/api/models/limits",
        "/api/image-models/save",
        "/api/image-models/delete",
        "/api/attachments/{id}",
        "/api/preview",
        "/api/preview/raw",
        "/api/preview/annotations",
        "/api/preview/annotations/delete",
        "/dcp/v1/connect",
    ] {
        map.remove(path);
    }
    map.insert("/api/client/push/register", "D03 APNs / D02");
    map.insert("/api/client/push/unregister", "D03 APNs / D02");
    map.insert("/api/devices/phone", "D04 devices / D21 finance");
    map
}
pub async fn assemble(
    store: PgStore,
    settings: Settings,
    shutdown: CancellationToken,
) -> Result<Application> {
    let Settings {
        auth,
        bridge,
        public_core,
        workspace_core,
        origin,
        cipher,
        files_key,
        vault,
    } = settings;
    if public_core.is_empty()
        || workspace_core.is_empty()
        || auth.epoch == 0
        || auth.incoming.same_as(&auth.outgoing)
        || bridge.same_as(&auth.incoming)
        || bridge.same_as(&auth.outgoing)
    {
        return Err(CoreError::Invalid);
    }
    let job = job_context(&auth).await?;
    job.claim(
        &store,
        &Call {
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            cancel: shutdown.child_token(),
        },
    )
    .await?;
    let auth = Arc::new(auth);
    // Validate the job's real PG role and initialized workspace before listening.
    store
        .read(&job)
        .await?
        .sync_head(
            &public_core,
            &workspace_core,
            core_domain::domains::sync_push::now_ms(),
        )
        .await?;
    let owner = core_domain::domains::devices::Owner {
        workspace: "personal".into(),
        user: "local-owner".into(),
        core: workspace_core.clone(),
        public_core: public_core.clone(),
        host: None,
        nex_user: None,
    };
    let links = Arc::new(adapters::Links::new(
        auth.clone(),
        origin,
        cipher,
        store.clone(),
    )?);
    let unavailable = unavailable();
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
        store,
        auth,
    )
    .with_service(http::jobs::Authorization(job.clone()))
    .with_service(vault)
    .with_service(devices::gateway(owner, links.clone()))
    .with_service(links.sync(workspace_core))
    .with_service(links.models())
    .with_service(links.bots())
    .with_service(links.files(files_key))
    .with_service(domains::identity::Avatars(links))
    .with_unavailable(unavailable);
    let router = crate::router(state.clone()).merge(http::with_request_ids(bridge::router(
        state.clone(),
        job,
        bridge,
    )));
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
    edge_internal: SocketAddr,
    #[cfg(unix)]
    edge_internal_socket: Option<PathBuf>,
}
pub async fn start() -> io::Result<()> {
    let invalid = || io::Error::other("invalid workspace startup configuration");
    let file = std::env::var_os("CORE_SERVICE_CONFIG").ok_or_else(invalid)?;
    let c: Config = serde_json::from_slice(&std::fs::read(file)?).map_err(|_| invalid())?;
    if c.wid.is_nil()
        || c.cut_id.is_nil()
        || c.cut_epoch == 0
        || !c.edge_internal.ip().is_loopback()
    {
        return Err(invalid());
    }
    let shutdown = CancellationToken::new();
    let permit = Permit {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        revoked: CancellationToken::new(),
    };
    let database = zeroize::Zeroizing::new(
        std::env::var("CORE_SERVICE_TEST_DATABASE_URL").map_err(|_| invalid())?,
    );
    let url = reqwest::Url::parse(&database).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "postgres" | "postgresql")
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        || !url.path().to_ascii_lowercase().contains("test")
        || url.query().is_some()
    {
        return Err(invalid());
    }
    let store = PgStore::connect(&database, 8, permit)
        .await
        .map_err(|_| io::Error::other("workspace database unavailable"))?;
    let keys = |p: &PathBuf| Key::load(p).map_err(|_| invalid());
    let incoming = keys(&c.incoming)?;
    let outgoing = keys(&c.outgoing)?;
    let bridge = keys(&c.bridge)?;
    let master = keys(&c.workspace_key)?;
    if [&incoming, &outgoing, &bridge]
        .iter()
        .any(|k| master.same_as(k))
    {
        return Err(invalid());
    }
    let root = zeroize::Zeroizing::new(std::fs::read(c.workspace_key)?);
    let endpoint = EdgeEndpoint::Loopback(c.edge_internal);
    #[cfg(unix)]
    let endpoint = match c.edge_internal_socket {
        Some(path) if path.is_absolute() => EdgeEndpoint::Unix(path),
        Some(_) => return Err(invalid()),
        None => endpoint,
    };
    let app = assemble(
        store,
        Settings {
            auth: WorkspaceAuth {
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
            cipher: Arc::new(WorkspaceCipher::from_root(&root, None).map_err(|_| invalid())?),
            files_key: WorkspaceCipher::from_root(&root, None).map_err(|_| invalid())?,
            vault: VaultKey::from_root(&root, None).map_err(|_| invalid())?,
        },
        shutdown,
    )
    .await
    .map_err(|_| io::Error::other("workspace admission failed"))?;
    #[cfg(unix)]
    if std::env::var_os("CORE_SERVICE_SOCKET").is_some() {
        let (listener, _socket) = http::private_socket::bind("CORE_SERVICE_SOCKET").await?;
        return app.serve(listener).await;
    }
    let addr = http::listen_addr("CORE_SERVICE_ADDR", 8801)?;
    if !addr.ip().is_loopback() {
        return Err(invalid());
    }
    app.serve(tokio::net::TcpListener::bind(addr).await?).await
}
