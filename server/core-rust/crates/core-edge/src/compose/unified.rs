//! Explicit unified deployment. The public, W-return and admin listeners
//! have distinct loopback addresses. No legacy RPC secret is provisioned.
use super::*;
use crate::domains::{shared_feishu, sync_push, wecom as wecom_domain};
use core_domain::site::account::{self, RouteMode};
use core_store::Store;

const INTERNAL: &[&[http::Route]] = &[
    identity::INTERNAL_ROUTES,
    sync_push::INTERNAL_ROUTES,
    wecom_domain::INTERNAL_ROUTES,
    shared_feishu::INTERNAL_ROUTES,
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnifiedSettings {
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    core_id: String,
    primary: Uuid,
    workspace_epoch: u64,
    origin: String,
    listen: SocketAddr,
    internal_listen: SocketAddr,
    admin_listen: SocketAddr,
    workspace: SocketAddr,
    #[serde(default)]
    workspace_admin: Option<SocketAddr>,
    #[serde(default)]
    workspace_admin_key: Option<PathBuf>,
    #[serde(default)]
    shared_runtime_login: Option<String>,
    #[serde(default)]
    auto_provision_signup: bool,
    /// Omit once every account is in the Rust directory.
    passthrough_node: Option<SocketAddr>,
    /// A built UI also moves public downloads to G during migration.
    ui: Option<PathBuf>,
    issuer: Option<SocketAddr>,
    protection: PathBuf,
    g_to_w: PathBuf,
    w_to_g: PathBuf,
    admin_key: PathBuf,
    bridge: PathBuf,
    index: PathBuf,
    root: PathBuf,
    wecom_inventory: Option<PathBuf>,
    wecom_inventory_sha256: Option<String>,
    /// Frozen roster alongside primary, independent of the inventory file.
    #[serde(default)]
    wecom_additional_accounts: HashSet<Uuid>,
}

impl UnifiedSettings {
    fn cutover(&self, path: &std::path::Path) -> Result<Option<wecom_domain::Cutover>> {
        use crate::composition::wecom::{CutoverSpec, load_required};
        match (&self.wecom_inventory, &self.wecom_inventory_sha256) {
            (None, None) if self.wecom_additional_accounts.is_empty() => Ok(None),
            (Some(inventory), Some(sha256)) => load_required(CutoverSpec {
                wid: self.wid,
                cut_id: self.cut_id,
                cut_epoch: self.cut_epoch,
                primary: self.primary,
                legacy: &self.wecom_additional_accounts,
                config_dir: path.parent().ok_or(CoreError::Invalid)?,
                inventory,
                sha256,
                owner_ref: &self.root,
            })
            .map(Some),
            _ => Err(CoreError::Invalid),
        }
    }

    fn validate(&self) -> Result<()> {
        let mut ports = HashSet::new();
        let addresses = [
            self.listen,
            self.internal_listen,
            self.admin_listen,
            self.workspace,
        ];
        let local = admission::origin(&self.origin);
        if self.wid.is_nil()
            || self.cut_id.is_nil()
            || self.wid == self.cut_id
            || self.cut_epoch == 0
            || self.workspace_epoch == 0
            || self.auto_provision_signup
                && (self.workspace_epoch > i64::MAX as u64
                    || self.workspace_admin.is_none()
                    || self.workspace_admin_key.is_none()
                    || self.shared_runtime_login.as_deref().is_none_or(|login| {
                        login.is_empty()
                            || login.len() > 63
                            || login.trim() != login
                            || login.chars().any(char::is_control)
                    }))
            || self.core_id.trim().is_empty()
            || !(local || self.origin == "https://bot.nexorai.com.cn")
            || self.issuer.is_some() && !(local && cfg!(feature = "local-compose"))
            || self.workspace_admin.is_some() != self.workspace_admin_key.is_some()
            || !addresses
                .into_iter()
                .chain(self.passthrough_node)
                .chain(self.issuer)
                .chain(self.workspace_admin)
                .all(|a| admission::endpoint(a) && ports.insert(a))
            || !matches!(account::route_mode()?, RouteMode::Plain)
            || [
                "CORE_EDGE_CONFIG",
                "CORE_EDGE_INTERNAL_SOCKET",
                "CORE_CANARY_WORKSPACE_KEY",
                "CORE_CANARY_EMAIL_SHA256",
            ]
            .iter()
            .any(|v| std::env::var_os(v).is_some())
        {
            return Err(CoreError::Invalid);
        }
        Ok(())
    }
}

async fn assemble(
    c: &UnifiedSettings,
    path: &std::path::Path,
    shutdown: CancellationToken,
) -> Result<(Application, Key)> {
    c.validate()?;
    let cutover = c.cutover(path)?;
    let oss = OssConfig::from_env()?;
    let mut keys = Vec::new();
    let (master, root) = admission::key(&c.root)?;
    for path in [&c.g_to_w, &c.w_to_g, &c.admin_key, &c.bridge, &c.index] {
        let (key, _) = admission::key(path)?;
        if key.same_as(&master) || keys.iter().any(|k| key.same_as(k)) {
            return Err(CoreError::Invalid);
        }
        keys.push(key);
    }
    let signup_admin = if c.auto_provision_signup {
        let (key, _) = admission::key(c.workspace_admin_key.as_deref().ok_or(CoreError::Invalid)?)?;
        if key.same_as(&master) || keys.iter().any(|k| key.same_as(k)) {
            return Err(CoreError::Invalid);
        }
        Some((
            Backend::new(
                Endpoint::Loopback(c.workspace_admin.ok_or(CoreError::Invalid)?),
                key,
                16,
            )?,
            c.shared_runtime_login.clone().ok_or(CoreError::Invalid)?,
        ))
    } else {
        None
    };
    let [incoming, outgoing, admin, bridge, index]: [Key; 5] =
        keys.try_into().map_err(|_| CoreError::Invalid)?;
    let workspace_admin = match (c.workspace_admin, &c.workspace_admin_key) {
        (Some(addr), Some(key_path)) => {
            let (ws_admin_key, _) = admission::key(key_path)?;
            if ws_admin_key.same_as(&master)
                || [&incoming, &outgoing, &admin, &bridge, &index]
                    .iter()
                    .any(|k| ws_admin_key.same_as(k))
            {
                return Err(CoreError::Invalid);
            }
            Some(identity::WorkspaceAdminClient::new(
                addr,
                ws_admin_key,
                c.workspace_epoch,
            )?)
        }
        (None, None) => None,
        _ => return Err(CoreError::Invalid),
    };
    let proxy = identity::trust_proxy_from_env()?;
    let secret = identity::user_service_secret_from_env()?;
    let provider = match c.issuer {
        Some(addr) => ProviderClient::loopback(addr, secret.as_deref().map(Vec::as_slice))?,
        None => {
            if !admission::origin(&c.origin) && (proxy.is_none() || secret.is_none()) {
                return Err(CoreError::Forbidden);
            }
            ProviderClient::new(secret.as_deref().map(Vec::as_slice))?
        }
    };
    let url = zeroize::Zeroizing::new(
        std::env::var("CORE_EDGE_UNIFIED_DATABASE_URL").map_err(|_| CoreError::Invalid)?,
    );
    let parsed = url::Url::parse(&url).map_err(|_| CoreError::Invalid)?;
    if !matches!(parsed.scheme(), "postgres" | "postgresql")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
        || parsed.username().is_empty()
        || parsed.path().len() < 2
    {
        return Err(CoreError::Invalid);
    }
    let store = PgStore::connect(
        &url,
        16,
        Permit {
            wid: c.wid,
            cut_id: c.cut_id,
            cut_epoch: c.cut_epoch,
            revoked: CancellationToken::new(),
        },
    )
    .await?;
    let call = Call {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancel: shutdown.child_token(),
    };
    let job = identity::job_context(c.wid, c.cut_epoch, &call).await?;
    let workspace = Endpoint::Loopback(c.workspace);
    let epoch = c.workspace_epoch;
    let passthrough = c
        .passthrough_node
        .map(identity::PassthroughBackend::new)
        .transpose()?;
    // Network still requires a legacy RPC slot. Unified G has no legacy
    // roster or RPC key, and port zero is never a live Node endpoint.
    let legacy = c
        .passthrough_node
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
    let network = Network::new(
        c.primary,
        epoch,
        HashSet::new(),
        Backend::new(workspace.clone(), incoming.clone(), 4096)?,
        Backend::new(
            Endpoint::Loopback(legacy),
            Key::new(&core_domain::domains::identity::random::<32>()?)?,
            1,
        )?,
        outgoing.clone(),
        &workspace_routes(),
    )?;
    let verifier = deletion::open(&c.protection, c.cut_id)
        .inspect_err(|_| eprintln!("D02 cannot open protected deletion receipts"))?;
    let protection = ProtectionLog::pending(&c.protection, c.cut_id, c.wid, true)?;
    let link = Arc::new(bridge::Bridge::new(
        workspace.clone(),
        bridge.clone(),
        c.primary,
        epoch,
    )?);
    let bindings = Bindings {
        devices: link.clone(),
        events: link,
        legacy: Arc::new(network.accounts()),
        index_key: index,
        protection: protection.clone(),
    };
    let account_endpoint = workspace.clone();
    let mut gateway = Gateway::new(
        store,
        job,
        network,
        provider,
        Vault::new(&*root, None)?,
        (&c.core_id, &c.origin),
        bindings,
    )?
    .with_wecom_cutover(cutover.is_some())
    .with_unified(passthrough)?
    .with_signup_admin(signup_admin)
    .with_account_bridge(move |wid| {
        Ok(Arc::new(bridge::Bridge::new(
            account_endpoint.clone(),
            bridge.clone(),
            wid,
            epoch,
        )?))
    })
    .ingress(
        &identity::local_hosts(c.listen),
        proxy,
        oss.upload_origin().as_deref(),
    )?;
    if let Some(ws_admin) = workspace_admin {
        gateway = gateway.with_workspace_admin(ws_admin);
    }
    let g = Arc::new(gateway);
    let speech = speech::gate(
        &c.origin,
        workspace.clone(),
        incoming.clone(),
        c.primary,
        epoch,
        g.clone(),
    )?;
    let (public, internal) = channels::install(
        g,
        shutdown,
        &workspace,
        c.primary,
        epoch,
        [&incoming, &outgoing],
    )?;
    let public = public
        .with_service(protection)
        .with_service(verifier)
        .with_service(speech);
    // Recover an explicitly pinned inventory without installing the legacy
    // RPC bridge. Unified G has no G-to-Node signing key or legacy roster.
    let public = match cutover {
        Some(cutover) => public.with_service(cutover),
        None => public,
    };
    let assets = Assets::new(
        c.ui.as_deref(),
        &c.origin,
        oss.attachments,
        true,
        Downloads::new(oss.mirror)?,
    )?;
    let internal = internal.with_service(assets.downloads.clone());
    let public = public.with_service(assets);
    Ok((Application { public, internal }, admin))
}

pub(super) async fn start(path: PathBuf) -> io::Result<()> {
    if cfg!(feature = "account-canary") {
        return Err(io::Error::other(
            "unified edge requires Plain mode (build with --features local-compose, without account-canary)",
        ));
    }
    let invalid = || io::Error::other("invalid unified edge configuration");
    let c: UnifiedSettings =
        serde_json::from_slice(&std::fs::read(&path)?).map_err(|_| invalid())?;
    let stop = CancellationToken::new();
    let (app, key) = assemble(&c, &path, stop.clone()).await.map_err(|e| {
        eprintln!("unified edge assemble error: {e:?}");
        invalid()
    })?;
    let gateway = app
        .public
        .service::<Arc<Gateway>>()
        .map_err(|_| invalid())?;
    let store = app.public.store().map_err(|_| invalid())?.clone();
    let expected_issuer = c
        .issuer
        .map(|a| format!("http://{a}"))
        .unwrap_or_else(|| core_domain::site::config::ISSUER.into());
    let wid = c.wid;
    let cut_epoch = c.cut_epoch;
    let primary = c.primary;
    let check_stop = stop.clone();
    let admitted = async move {
        let call = Call {
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
            cancel: check_stop,
        };
        let job = identity::job_context(wid, cut_epoch, &call)
            .await
            .map_err(|e| io::Error::other(format!("unified edge job context: {e:?}")))?;
        let mut tx = store
            .read(&job)
            .await
            .map_err(|e| io::Error::other(format!("unified edge read after claim: {e:?}")))?;
        tx.account_route_by_wid(primary)
            .await
            .map_err(|e| io::Error::other(format!("unified edge account_route: {e:?}")))?;
        let p = tx
            .provider()
            .await
            .map_err(|e| io::Error::other(format!("unified edge provider: {e:?}")))?;
        if !p.connected || p.base != expected_issuer {
            return Err(io::Error::other("unified edge provider mismatch"));
        }
        Ok(())
    };
    let public = TcpListener::bind(c.listen).await?;
    let internal = TcpListener::bind(c.internal_listen).await?;
    let admin = TcpListener::bind(c.admin_listen).await?;
    let servers = serve_pair(
        stop.clone(),
        http::serve_tcp(public, crate::router(app.public.clone()), stop.clone()),
        serve_pair(
            stop.clone(),
            http::serve(internal, http::router(INTERNAL, app.internal), stop.clone()),
            http::serve(admin, gateway.admin_router(key), stop),
        ),
    );
    http::supervise_checked(&app.public, EDGE_JOBS, admitted, servers).await
}

#[test]
fn unified_settings_accept_legacy_and_standalone_files() {
    use serde_json::json;

    let mut config = json!({
        "wid": Uuid::new_v4(), "cut_id": Uuid::new_v4(), "primary": Uuid::new_v4(),
        "cut_epoch": 1, "workspace_epoch": 1, "core_id": "fixture",
        "origin": "http://127.0.0.1:8800", "listen": "127.0.0.1:8800",
        "internal_listen": "127.0.0.1:8801", "admin_listen": "127.0.0.1:8802",
        "workspace": "127.0.0.1:8803", "passthrough_node": "127.0.0.1:8799",
        "protection": "log", "g_to_w": "incoming", "w_to_g": "outgoing",
        "admin_key": "admin", "bridge": "bridge", "index": "index", "root": "root"
    });
    let legacy: UnifiedSettings = serde_json::from_value(config.clone()).unwrap();
    assert_eq!(
        legacy.passthrough_node,
        Some("127.0.0.1:8799".parse().unwrap())
    );
    assert!(legacy.ui.is_none());

    config.as_object_mut().unwrap().remove("passthrough_node");
    let api: UnifiedSettings = serde_json::from_value(config.clone()).unwrap();
    assert!(api.passthrough_node.is_none() && api.ui.is_none());

    config["passthrough_node"] = json!(null);
    config["ui"] = json!("release/ui");
    let standalone: UnifiedSettings = serde_json::from_value(config).unwrap();
    assert!(standalone.passthrough_node.is_none());
    assert_eq!(standalone.ui, Some(PathBuf::from("release/ui")));
}

#[test]
fn unified_settings_validate_requires_plain_route_mode() {
    use serde_json::json;

    let settings: UnifiedSettings = serde_json::from_value(json!({
        "wid": Uuid::new_v4(), "cut_id": Uuid::new_v4(), "primary": Uuid::new_v4(),
        "cut_epoch": 1, "workspace_epoch": 1, "core_id": "fixture",
        "origin": "https://bot.nexorai.com.cn", "listen": "127.0.0.1:26101",
        "internal_listen": "127.0.0.1:26102", "admin_listen": "127.0.0.1:26104",
        "workspace": "127.0.0.1:26103", "passthrough_node": "127.0.0.1:8799",
        "protection": "log", "g_to_w": "incoming", "w_to_g": "outgoing",
        "admin_key": "admin", "bridge": "bridge", "index": "index", "root": "root"
    }))
    .unwrap();
    if cfg!(feature = "account-canary") {
        assert!(settings.validate().is_err());
    } else {
        assert!(settings.validate().is_ok());
    }
}
