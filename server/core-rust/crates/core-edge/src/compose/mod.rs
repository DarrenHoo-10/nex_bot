//! Public G and return-only G use different verifiers and one PG lease.
mod bridge;
use crate::{
    domains::{
        identity::{
            self, Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
        },
        public_assets::{Assets, Downloads},
    },
    http,
};
use core_domain::{
    CoreError, Result,
    domains::identity::{Key, Vault},
    ports::Call,
};
use core_store::postgres::{Permit, PgStore};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub core_id: String,
    pub primary: Uuid,
    pub workspace_epoch: u64,
    pub legacy: HashSet<Uuid>,
    pub workspace: SocketAddr,
    pub node: SocketAddr,
    #[cfg(unix)]
    pub workspace_socket: Option<PathBuf>,
    #[cfg(unix)]
    pub node_socket: Option<PathBuf>,
    pub issuer: SocketAddr,
    pub origin: String,
    pub ui: Option<PathBuf>,
    pub protection: PathBuf,
    pub g_to_w: PathBuf,
    pub w_to_g: PathBuf,
    pub g_to_n: PathBuf,
    pub bridge: PathBuf,
    pub index: PathBuf,
    pub root: PathBuf,
}
pub struct Application {
    pub public: http::AppState,
    pub internal: http::AppState,
}
impl Application {
    pub async fn serve(self, public: TcpListener, internal: TcpListener) -> io::Result<()> {
        if !public.local_addr()?.ip().is_loopback() || !internal.local_addr()?.ip().is_loopback() {
            return Err(io::Error::other("local composition requires loopback"));
        }
        self.listen(public, internal).await
    }
    async fn listen<L>(self, public: TcpListener, internal: L) -> io::Result<()>
    where
        L: axum::serve::Listener,
        L::Addr: std::fmt::Debug,
    {
        let shutdown = self.public.shutdown.clone();
        let listeners = serve_pair(
            shutdown.clone(),
            http::serve_tcp(public, crate::router(self.public.clone()), shutdown.clone()),
            http::serve(internal, crate::internal_router(self.internal), shutdown),
        );
        http::supervise_with(&self.public, &[identity::JOBS], listeners).await
    }
}
const TEMPLATES: &[&str] = &[
    "/api/bots/avatars/{id}",
    "/api/bots/lifecycle/operations/{id}",
    "/api/attachments/{id}",
    "/api/secrets/{id}",
    "/api/secrets/{id}/restore",
    "/api/secrets/{id}/reveal-ticket",
    "/api/secret-requests/{id}/submit",
    "/api/secret-requests/{id}/dismiss",
    "/api/secret-requests/{id}/reveal",
    "/hooks/github/{monitor}",
    "/feishu/s/{token}",
];
pub async fn assemble(
    store: PgStore,
    c: Settings,
    shutdown: CancellationToken,
) -> Result<Application> {
    if c.cut_id.is_nil()
        || c.cut_epoch == 0
        || c.workspace_epoch == 0
        || !c.workspace.ip().is_loopback()
        || !c.node.ip().is_loopback()
        || c.workspace == c.node
        || c.issuer == c.workspace
        || c.issuer == c.node
    {
        return Err(CoreError::Invalid);
    }
    let mut keys = vec![];
    for path in [
        &c.g_to_w, &c.w_to_g, &c.g_to_n, &c.bridge, &c.index, &c.root,
    ] {
        let key = Key::load(path)?;
        if keys.iter().any(|other| key.same_as(other)) {
            return Err(CoreError::Invalid);
        }
        keys.push(key);
    }
    let root = zeroize::Zeroizing::new(std::fs::read(c.root).map_err(|_| CoreError::Invalid)?);
    let vault = Vault::new(&root, None)?;
    let workspace = Endpoint::Loopback(c.workspace);
    let node = Endpoint::Loopback(c.node);
    #[cfg(unix)]
    let workspace = c.workspace_socket.map_or(workspace, Endpoint::Unix);
    #[cfg(unix)]
    let node = c.node_socket.map_or(node, Endpoint::Unix);
    #[cfg(unix)]
    if matches!((&workspace,&node),(Endpoint::Unix(w),Endpoint::Unix(n)) if w==n) {
        return Err(CoreError::Invalid);
    }
    let network = Network::new(
        c.primary,
        c.workspace_epoch,
        c.legacy,
        Backend::new(workspace.clone(), keys[0].clone(), 64)?,
        Backend::new(node, keys[2].clone(), 64)?,
        keys[1].clone(),
        TEMPLATES,
    )?;
    let legacy = Arc::new(network.accounts());
    let link = Arc::new(bridge::Bridge::new(
        workspace,
        keys[3].clone(),
        c.primary,
        c.workspace_epoch,
    )?);
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: shutdown.child_token(),
    };
    let job = identity::job_context(c.wid, c.cut_epoch, &call).await?;
    job.claim(&store, &call).await?;
    let gateway = Arc::new(Gateway::new(
        store,
        job,
        network,
        ProviderClient::loopback(c.issuer)?,
        vault,
        (&c.core_id, &c.origin),
        Bindings {
            legacy,
            protection: ProtectionLog::open(&c.protection, c.cut_id)?,
            index_key: keys[4].clone(),
            devices: link.clone(),
            events: link,
        },
    )?);
    if gateway.read().await?.provider().await?.base != format!("http://{}", c.issuer) {
        return Err(CoreError::Invalid);
    }
    let (public, internal) = gateway.install(shutdown);
    let assets = Assets::new(
        c.ui.as_deref(),
        &c.origin,
        false,
        true,
        Downloads::new(None)?,
    )?;
    let disabled = HashMap::from([
        ("/api/client/downloads", "D01 release mirror"),
        ("/api/client/update", "D01 release mirror"),
        (
            "/api/client/installer/{platform}/{file}",
            "D01 release mirror",
        ),
        (core_wire::domains::dictation::PATH, "D05 dictation"),
    ]);
    eprintln!(
        "G unavailable: D01 downloads / D03 APNs / D04 client list / D05 dictation / D18 D20 D21"
    );
    Ok(Application {
        public: public.with_service(assets).with_unavailable(disabled),
        internal: internal.with_unavailable(HashMap::from([
            ("/internal/push/bind", "D03 push directory / D02"),
            ("/internal/push/check", "D03 push directory / D02"),
        ])),
    })
}
pub async fn start() -> io::Result<()> {
    let invalid = || io::Error::other("invalid edge startup configuration");
    let file = std::env::var_os("CORE_EDGE_CONFIG").ok_or_else(invalid)?;
    let c: Settings = serde_json::from_slice(&std::fs::read(file)?).map_err(|_| invalid())?;
    let public = http::listen_addr("CORE_EDGE_ADDR", 8800)?;
    let internal = http::listen_addr("CORE_EDGE_INTERNAL_ADDR", 8802)?;
    if !public.ip().is_loopback() || !internal.ip().is_loopback() {
        return Err(invalid());
    }
    let public = TcpListener::bind(public).await?;
    // Bind the return listener after startup validation.
    let database = zeroize::Zeroizing::new(
        std::env::var("CORE_EDGE_TEST_DATABASE_URL").map_err(|_| invalid())?,
    );
    let url = reqwest::Url::parse(&database).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "postgres" | "postgresql")
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        || !url.path().to_ascii_lowercase().contains("test")
        || url.query().is_some()
    {
        return Err(invalid());
    }
    let permit = Permit {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        revoked: CancellationToken::new(),
    };
    let store = PgStore::connect(&database, 6, permit)
        .await
        .map_err(|_| io::Error::other("edge database unavailable"))?;
    let app = assemble(store, c, CancellationToken::new())
        .await
        .map_err(|_| io::Error::other("edge admission failed"))?;
    #[cfg(unix)]
    if std::env::var_os("CORE_EDGE_INTERNAL_SOCKET").is_some() {
        let (listener, _socket) = http::private_socket::bind("CORE_EDGE_INTERNAL_SOCKET").await?;
        return app.listen(public, listener).await;
    }
    app.serve(public, TcpListener::bind(internal).await?).await
}

async fn serve_pair(
    shutdown: CancellationToken,
    public: impl Future<Output = std::io::Result<()>>,
    private: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<()> {
    // Even an error before a listener enters graceful shutdown must wake its
    // peer. Keep polling both futures until both have drained.
    let (a, b) = tokio::join!(
        async {
            let result = public.await;
            shutdown.cancel();
            result
        },
        async {
            let result = private.await;
            shutdown.cancel();
            result
        },
    );
    a.and(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn listener_error_waits_for_peer_in_both_directions() {
        for public_fails in [false, true] {
            let shutdown = CancellationToken::new();
            let start = tokio::time::Instant::now();
            let fail = async { Err(std::io::Error::other("listener failed")) };
            let peer = async {
                shutdown.cancelled().await;
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                Ok(())
            };
            let result = if public_fails {
                serve_pair(shutdown.clone(), fail, peer).await
            } else {
                serve_pair(shutdown.clone(), peer, fail).await
            };
            assert!(result.is_err());
            assert_eq!(start.elapsed().as_secs(), 3);
        }
    }
}

#[cfg(test)]
mod integration;
