//! Public G and return-only G use different verifiers and one PG lease.
mod bridge;
mod channels;
mod deletion;
#[cfg(any(unix, test))]
mod probe_speech;
pub(crate) mod speech;
mod unified;
mod wecom;
use crate::{
    domains::{
        identity::{
            self, Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
        },
        public_assets::{Assets, Downloads, Mirror},
    },
    http,
};
use core_domain::domains::identity::Key;
use core_domain::{CoreError, Result, domains::identity::Vault, ports::Call};
use core_service::compose::{admission, workspace_routes};
use core_store::postgres::{Permit, PgStore};
use serde::Deserialize;
use std::{collections::HashSet, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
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
    // Old development settings may still include this key. Never interpret
    // it as a command to attach an application.
    #[serde(default, rename = "shared_feishu", skip_serializing)]
    _retired_handoff: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    pub wecom_inventory: Option<PathBuf>,
    #[serde(default)]
    pub wecom_inventory_sha256: Option<String>,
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
const EDGE_JOBS: &[&[http::jobs::Job]] = &[identity::JOBS, crate::domains::wecom::JOBS];
pub struct Application {
    pub public: http::AppState,
    pub internal: http::AppState,
}
fn verify_services(public: &http::AppState, internal: &http::AppState) -> io::Result<()> {
    for state in [public, internal] {
        state.require::<Arc<Gateway>>()?;
        state.require::<http::jobs::Authorization>()?;
        state.require::<Arc<crate::composition::feishu::SharedFeishu>>()?;
    }
    public.require::<ProtectionLog>()?;
    public.require::<identity::DeletionVerifier>()?;
    public.require::<Assets>()?;
    public.require::<crate::domains::dictation::Gate>()
}

impl Application {
    #[cfg(test)]
    async fn serve(self, public: TcpListener, internal: TcpListener) -> io::Result<()> {
        if !admission::endpoint(public.local_addr()?)
            || !admission::endpoint(internal.local_addr()?)
        {
            return Err(io::Error::other("local composition requires loopback"));
        }
        self.serve_bound(public, internal).await
    }

    async fn bind(self, public: SocketAddr, internal: SocketAddr) -> io::Result<()> {
        let public = TcpListener::bind(public).await?;
        #[cfg(unix)]
        if std::env::var_os("CORE_EDGE_INTERNAL_SOCKET").is_some() {
            let (listener, _socket) =
                http::private_socket::bind("CORE_EDGE_INTERNAL_SOCKET").await?;
            return self.serve_bound(public, listener).await;
        }
        self.serve_bound(public, TcpListener::bind(internal).await?)
            .await
    }

    async fn serve_bound<L>(self, public: TcpListener, internal: L) -> io::Result<()>
    where
        L: axum::serve::Listener,
        L::Addr: std::fmt::Debug,
    {
        verify_services(&self.public, &self.internal)?;
        let shutdown = self.public.shutdown.clone();
        let server = serve_pair(
            shutdown.clone(),
            http::serve_tcp(public, crate::router(self.public.clone()), shutdown.clone()),
            http::serve(internal, crate::internal_router(self.internal), shutdown),
        );
        http::supervise_with(&self.public, EDGE_JOBS, server).await
    }
}

#[cfg(test)]
async fn assemble(store: PgStore, c: Settings, shutdown: CancellationToken) -> Result<Application> {
    use core_store::Store;
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: shutdown.child_token(),
    };
    let job = identity::job_context(c.wid, c.cut_epoch, &call).await?;
    if store.read(&job).await?.provider().await?.base != format!("http://{}", c.issuer) {
        return Err(CoreError::Invalid);
    }
    compose(store, c, shutdown).await
}

#[cfg(test)]
async fn compose(store: PgStore, c: Settings, shutdown: CancellationToken) -> Result<Application> {
    let trust_proxy = identity::trust_proxy_from_env()?;
    compose_with_ingress(store, c, shutdown, &[], trust_proxy, None).await
}

async fn compose_with_ingress(
    store: PgStore,
    c: Settings,
    shutdown: CancellationToken,
    local: &[String],
    trust_proxy: Option<&str>,
    config_dir: Option<&std::path::Path>,
) -> Result<Application> {
    if c.wid.is_nil()
        || c.cut_id.is_nil()
        || !admission::deployment_origin(&c.origin)
        || !admission::endpoint(c.issuer)
        || c.cut_epoch == 0
        || c.workspace_epoch == 0
        || !admission::endpoint(c.workspace)
        || !admission::endpoint(c.node)
        || c.workspace == c.node
        || c.issuer == c.workspace
        || c.issuer == c.node
    {
        return Err(CoreError::Invalid);
    }
    let mut keys = vec![];
    for path in [&c.g_to_w, &c.w_to_g, &c.g_to_n, &c.bridge, &c.index] {
        let (key, _) = admission::key(path)?;
        if keys.iter().any(|other| key.same_as(other)) {
            return Err(CoreError::Invalid);
        }
        keys.push(key);
    }
    let (master, root) = admission::key(&c.root)?;
    if keys.iter().any(|key| key.same_as(&master)) {
        return Err(CoreError::Invalid);
    }
    let wecom_cutover = wecom::load_optional(&c, config_dir)?;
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
    let secret = identity::user_service_secret_from_env()?;
    let mode = core_domain::site::account::route_mode()?;
    let signup_email = std::env::var_os("CORE_CANARY_EMAIL_SHA256");
    let (store, provider) = if cfg!(feature = "account-canary") {
        if !c.legacy.is_empty()
            || c.ui.is_some()
            || secret.is_none()
            || trust_proxy != Some("x-real-ip")
        {
            return Err(CoreError::Forbidden);
        }
        let store = match mode {
            core_domain::site::account::RouteMode::ForwardMigrated(expected_key) => {
                if wecom_cutover.is_some() {
                    return Err(CoreError::Forbidden);
                }
                store
                    .pin_forward(c.primary, &expected_key, &c.core_id)
                    .await?
            }
            core_domain::site::account::RouteMode::SignupSlot(slot) => {
                if std::env::var_os("CORE_CANARY_WORKSPACE_KEY").is_some()
                    || wecom_cutover.is_some()
                {
                    return Err(CoreError::Forbidden);
                }
                let expected_email = signup_email
                    .and_then(|v| v.into_string().ok())
                    .filter(|v| identity::valid_sha256_hex(v))
                    .ok_or(CoreError::Forbidden)?;
                store.pin_signup(c.primary, &slot, &expected_email).await?
            }
            core_domain::site::account::RouteMode::Canary => {
                if signup_email.is_some() {
                    return Err(CoreError::Forbidden);
                }
                let expected =
                    std::env::var("CORE_CANARY_WORKSPACE_KEY").map_err(|_| CoreError::Forbidden)?;
                store.pin_canary(c.primary, &expected).await?
            }
            core_domain::site::account::RouteMode::Plain => return Err(CoreError::Forbidden),
        };
        (
            store,
            ProviderClient::new(secret.as_deref().map(Vec::as_slice))?,
        )
    } else {
        if !matches!(mode, core_domain::site::account::RouteMode::Plain) || signup_email.is_some() {
            return Err(CoreError::Forbidden);
        }
        (
            store,
            ProviderClient::loopback(c.issuer, secret.as_deref().map(Vec::as_slice))?,
        )
    };
    let checked = Checked {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        workspace_epoch: c.workspace_epoch,
        primary: c.primary,
        legacy: c.legacy,
        core_id: c.core_id,
        origin: c.origin,
        protection: c.protection,
        ui: c.ui,
        provider,
        workspace,
        node,
        root,
        keys: keys.try_into().map_err(|_| CoreError::Invalid)?,
        primary_mode: None,
        wecom_cutover,
    };
    compose_checked(store, checked, shutdown, local, trust_proxy).await
}

// Only reached after either isolated development admission or pinned site
// admission. Test DSNs and issuer overrides are not part of this input.
struct Checked {
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    workspace_epoch: u64,
    primary: Uuid,
    legacy: HashSet<Uuid>,
    core_id: String,
    origin: String,
    protection: PathBuf,
    ui: Option<PathBuf>,
    provider: ProviderClient,
    workspace: Endpoint,
    node: Endpoint,
    root: zeroize::Zeroizing<[u8; 32]>,
    keys: [Key; 5],
    wecom_cutover: Option<crate::domains::wecom::Cutover>,
    primary_mode: Option<Box<dyn Fn() -> Result<core_domain::site::Mode> + Send + Sync>>,
}
// Release downloads may use OSS independently of attachment storage.
struct OssConfig {
    mirror: Option<Mirror>,
    attachments: bool,
}
impl OssConfig {
    fn from_env() -> Result<Self> {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let endpoint = var("OSS_ENDPOINT");
        let bucket = var("OSS_BUCKET");
        let id = var("OSS_ACCESS_KEY_ID");
        let secret = zeroize::Zeroizing::new(var("OSS_ACCESS_KEY_SECRET"));
        let mirror =
            if endpoint.is_empty() || bucket.is_empty() || id.is_empty() || secret.is_empty() {
                None
            } else {
                Some(Mirror::new(&endpoint, &bucket, &id, secret.as_bytes())?)
            };
        Ok(Self {
            mirror,
            attachments: var("NEX_ATTACHMENT_STORAGE") == "oss",
        })
    }

    fn upload_origin(&self) -> Option<String> {
        self.mirror
            .as_ref()
            .filter(|_| self.attachments)?
            .direct_upload_origin()
    }
}

async fn compose_checked(
    store: PgStore,
    c: Checked,
    shutdown: CancellationToken,
    local: &[String],
    trust_proxy: Option<&str>,
) -> Result<Application> {
    let wecom_cutover = c.wecom_cutover;
    if c.primary_mode.is_some() && wecom_cutover.is_none() {
        return Err(CoreError::MissingService);
    }
    let (keys, root, workspace, node) = (c.keys, c.root, c.workspace, c.node);
    let vault = Vault::new(&*root, None)?;
    let network = Network::new(
        c.primary,
        c.workspace_epoch,
        c.legacy,
        Backend::new(workspace.clone(), keys[0].clone(), 64)?,
        Backend::new(node, keys[2].clone(), 64)?,
        keys[1].clone(),
        &workspace_routes(),
    )?;
    let network = if let Some(check) = c.primary_mode {
        network.with_primary_mode(check)
    } else {
        network
    };
    let legacy = Arc::new(network.accounts());
    let link = Arc::new(bridge::Bridge::new(
        workspace.clone(),
        keys[3].clone(),
        c.primary,
        c.workspace_epoch,
    )?);
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: shutdown.child_token(),
    };
    let job = identity::job_context(c.wid, c.cut_epoch, &call).await?;
    let events = Arc::new(network.changes(Arc::new(bridge::Control)));
    let verifier = deletion::open(&c.protection, c.cut_id)
        .inspect_err(|_| eprintln!("D02 cannot open protected deletion receipts"))?;
    let protection = ProtectionLog::pending(&c.protection, c.cut_id, c.wid, true)?;
    let oss = OssConfig::from_env()?;
    let gateway = Arc::new(
        Gateway::new(
            store,
            job,
            network,
            c.provider,
            vault,
            (&c.core_id, &c.origin),
            Bindings {
                legacy,
                protection: protection.clone(),
                index_key: keys[4].clone(),
                devices: link,
                events,
            },
        )?
        .with_wecom_readiness(if wecom_cutover.is_some() {
            crate::domains::wecom::WecomReadiness::pending()
        } else {
            crate::domains::wecom::WecomReadiness::disabled()
        })
        .ingress(local, trust_proxy, oss.upload_origin().as_deref())?,
    );
    let speech = speech::gate(
        &c.origin,
        workspace.clone(),
        keys[0].clone(),
        c.primary,
        c.workspace_epoch,
        gateway.clone(),
    )?;
    let (public, internal) = channels::install(
        gateway,
        shutdown,
        &workspace,
        c.primary,
        c.workspace_epoch,
        [&keys[0], &keys[1]],
    )?;
    let assets = Assets::new(
        c.ui.as_deref(),
        &c.origin,
        oss.attachments,
        true,
        Downloads::new(oss.mirror)?,
    )?;
    let internal = internal.with_service(assets.downloads.clone());
    let public = public
        .with_service(verifier)
        .with_service(protection)
        .with_service(assets)
        .with_service(speech);
    let public = match wecom_cutover {
        Some(cutover) => public.with_wecom_cutover(cutover)?,
        None => public,
    };
    Ok(Application { public, internal })
}
#[cfg(unix)]
mod site;
pub async fn start() -> io::Result<()> {
    #[cfg(unix)]
    if std::env::var_os("CORE_PERMIT_FILE").is_some()
        || std::env::var_os("CORE_CONFIG_FILE").is_some()
    {
        return site::start().await;
    }
    if !cfg!(any(feature = "local-compose", feature = "account-canary")) {
        return Err(io::Error::other("controller admission is not configured"));
    }
    if let Some(path) = std::env::var_os("CORE_EDGE_UNIFIED_CONFIG") {
        return unified::start(path.into()).await;
    }
    let invalid = || io::Error::other("invalid edge startup configuration");
    let file = std::env::var_os("CORE_EDGE_CONFIG").ok_or_else(invalid)?;
    let config_path = PathBuf::from(&file);
    let config_dir = config_path
        .is_absolute()
        .then(|| config_path.parent())
        .flatten();
    let c: Settings =
        serde_json::from_slice(&std::fs::read(&config_path)?).map_err(|_| invalid())?;
    let public = http::listen_addr("CORE_EDGE_ADDR", 8800)?;
    let internal = http::listen_addr("CORE_EDGE_INTERNAL_ADDR", 8802)?;
    match core_domain::site::account::route_mode().map_err(|_| invalid())? {
        core_domain::site::account::RouteMode::SignupSlot(slot) => {
            let ports = admission::signup_ports(&slot).map_err(|_| invalid())?;
            if public != ports.edge_public
                || internal != ports.edge_internal
                || c.workspace != ports.workspace
                || c.node != ports.node
                || c.issuer != ports.issuer
                || c.cut_epoch != 1
                || c.workspace_epoch != 1
                || std::env::var_os("CORE_EDGE_INTERNAL_SOCKET").is_some()
            {
                return Err(invalid());
            }
            #[cfg(unix)]
            if c.workspace_socket.is_some() || c.node_socket.is_some() {
                return Err(invalid());
            }
        }
        core_domain::site::account::RouteMode::ForwardMigrated(_) => {
            admission::validate_forward_edge_ports(public, internal, c.workspace, c.node, c.issuer)
                .map_err(|_| invalid())?;
            if c.primary.is_nil()
                || c.wid == c.primary
                || c.wid == c.cut_id
                || c.primary == c.cut_id
                || !c.legacy.is_empty()
                || c.ui.is_some()
            {
                return Err(invalid());
            }
        }
        core_domain::site::account::RouteMode::Canary
        | core_domain::site::account::RouteMode::Plain => {}
    }
    let endpoints = [public, internal, c.workspace, c.node, c.issuer];
    if !endpoints.iter().copied().all(admission::endpoint)
        || endpoints.into_iter().collect::<HashSet<_>>().len() != endpoints.len()
        || !admission::deployment_origin(&c.origin)
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    admission::private_address(
        "CORE_EDGE_INTERNAL_SOCKET",
        &[c.workspace_socket.as_deref(), c.node_socket.as_deref()],
    )
    .map_err(|_| invalid())?;
    let permit = Permit {
        wid: c.wid,
        cut_id: c.cut_id,
        cut_epoch: c.cut_epoch,
        revoked: CancellationToken::new(),
    };
    let store = admission::connect(
        "CORE_EDGE_TEST_DATABASE_URL",
        permit,
        admission::Process::Edge(c.issuer),
    )
    .await
    .map_err(|_| invalid())?;
    let trust_proxy = identity::trust_proxy_from_env().map_err(|_| invalid())?;
    let local = identity::local_hosts(public);
    let app = compose_with_ingress(
        store,
        c,
        CancellationToken::new(),
        &local,
        trust_proxy,
        config_dir,
    )
    .await
    .map_err(|_| invalid())?;
    app.bind(public, internal).await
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

    #[test]
    fn direct_upload_only_allows_the_public_regional_bucket_when_enabled() {
        for endpoint in [
            "oss-cn-demo.aliyuncs.com",
            "https://sample.oss-cn-demo-internal.aliyuncs.com/",
        ] {
            let mut config = OssConfig {
                mirror: Some(Mirror::new(endpoint, "sample", "id", b"fixture").unwrap()),
                attachments: false,
            };
            assert!(config.upload_origin().is_none());
            config.attachments = true;
            assert_eq!(
                config.upload_origin().as_deref(),
                Some("https://sample.oss-cn-demo.aliyuncs.com")
            );
        }
        let config = OssConfig {
            mirror: Some(
                Mirror::new("oss-accelerate.aliyuncs.com", "sample", "id", b"fixture").unwrap(),
            ),
            attachments: true,
        };
        assert!(config.upload_origin().is_none());
    }

    #[test]
    fn missing_gateway_names_the_service_before_serving() {
        let state = http::AppState::locked(CancellationToken::new());
        let error = verify_services(&state, &state).unwrap_err();
        assert!(error.to_string().contains("identity::Gateway"));
    }

    #[test]
    fn legacy_and_workspace_templates_are_complete() {
        let paths = core_service::compose::workspace_paths();
        let routes = workspace_routes();
        for pair in [
            ("POST", "/api/cli-agents/sessions/worker-history"),
            ("POST", "/api/groups/board/list"),
            ("POST", "/api/groups/board/write"),
            ("POST", "/api/groups/work"),
            ("GET", "/api/ext/v1/groups/{id}/board"),
            ("POST", "/api/ext/v1/groups/{id}/board"),
            ("POST", "/api/ext/v1/groups/{id}/work"),
        ] {
            assert!(
                routes.contains(&pair),
                "missing workspace proxy method {pair:?}"
            );
        }
        let mut matcher = matchit::Router::new();
        for path in &paths {
            matcher.insert(*path, *path).unwrap();
        }
        for route in core_service::domains::REGISTRY
            .iter()
            .flat_map(|r| r.iter())
        {
            let path = route.path();
            if !path.starts_with("/internal/") {
                assert!(
                    routes.iter().any(|&(_, template)| template == path),
                    "no proxy method for {path}"
                );
            }
            let example = path
                .split('/')
                .map(|part| {
                    if part.starts_with('{') {
                        "fixture"
                    } else {
                        part
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            assert_eq!(*matcher.at(&example).unwrap().value, path);
        }
        let omitted: Vec<_> = core_service::compose::LEGACY
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let [verb, path, owner, _] =
                    line.split('\t').collect::<Vec<_>>().try_into().unwrap();
                let method = match verb {
                    "WS" | "HEAD" => "GET",
                    m => m,
                };
                (owner == "W" && !routes.contains(&(method, path))).then_some((verb, path))
            })
            .collect();
        assert!(omitted.is_empty(), "unregistered legacy paths: {omitted:?}");
    }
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
