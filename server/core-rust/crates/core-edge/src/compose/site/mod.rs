//! Only the controller launch contract can enter this path.
use super::*;
use crate::{http::site::Launch, probes};
use core_domain::site::{Role, config::Edge};
// Fixed by core-admin/site/setup.rs and setup/legacy-socket.sh.
const LEGACY_UID: u32 = 501;

mod inspect;
fn invalid() -> io::Error {
    io::Error::other("G site admission failed")
}

pub(super) async fn start() -> io::Result<()> {
    if core_domain::site::account::signup_slot()
        .map_err(|_| invalid())?
        .is_some()
        || core_domain::site::account::forward_workspace_key()
            .map_err(|_| invalid())?
            .is_some()
        || std::env::var_os("CORE_CANARY_EMAIL_SHA256").is_some()
        || std::env::var_os("CORE_CANARY_WORKSPACE_KEY").is_some()
    {
        return Err(invalid());
    }
    let launch = Launch::load(Role::Edge)?;
    let cfg: Edge = launch.config()?;
    if !cfg.valid(&launch.base, launch.permit)
        || std::env::var("CORE_EDGE_ADDR").ok() != Some(cfg.address.to_string())
    {
        return Err(invalid());
    }
    launch.release(&cfg.release, Some(&cfg.ui_root))?;
    launch.listener("CORE_EDGE_INTERNAL_SOCKET", &cfg.socket)?;
    launch.postgres(&cfg.postgres)?;
    launch.peer_socket(&cfg.legacy_socket, LEGACY_UID, 0o600)?;
    let permit = Permit {
        wid: cfg.wid,
        cut_id: cfg.cut_id,
        cut_epoch: cfg.cut_epoch,
        revoked: launch.revoked.clone(),
    };
    let store = PgStore::connect_site(
        &cfg.postgres,
        Role::Edge,
        permit.clone(),
        &cfg.public_core_id,
    )
    .await
    .map_err(|_| invalid())?;
    let store = store
        .pin_site_owner(&launch.base, &cfg)
        .await
        .map_err(|_| invalid())?;
    let keys = launch.keys([
        &cfg.g_to_w_key,
        &cfg.w_to_g_key,
        &cfg.legacy_key,
        &cfg.bridge_key,
        &cfg.routing_key,
        &cfg.root_key,
    ])?;
    let legacy: HashSet<_> = cfg.frozen.keys().copied().collect();
    let wecom_cutover =
        crate::composition::wecom::load_required(crate::composition::wecom::CutoverSpec {
            wid: cfg.wid,
            cut_id: cfg.cut_id,
            cut_epoch: cfg.cut_epoch,
            primary: cfg.primary_wid,
            legacy: &legacy,
            config_dir: &launch.base.join("config"),
            inventory: &cfg.wecom_inventory,
            sha256: &cfg.wecom_inventory_sha256,
            owner_ref: &cfg.root_key,
        })
        .map_err(|_| io::Error::other("D20 invalid or missing mandatory cutover inventory"))?;
    let key = |n: usize| Key::new(&keys[n]).map_err(|_| invalid());
    let site = launch.clone();
    let checked = Checked {
        wid: cfg.wid,
        cut_id: cfg.cut_id,
        cut_epoch: cfg.cut_epoch,
        workspace_epoch: cfg.cut_epoch,
        primary: cfg.primary_wid,
        legacy,
        wecom_cutover: Some(wecom_cutover),
        core_id: cfg.public_core_id,
        origin: cfg.public_origin,
        protection: cfg.protection,
        ui: Some(cfg.ui_root),
        provider: ProviderClient::from_env().map_err(|_| invalid())?,
        workspace: Endpoint::Unix(cfg.workspace_socket),
        node: Endpoint::Unix(cfg.legacy_socket.clone()),
        root: zeroize::Zeroizing::new(keys[5]),
        keys: [key(0)?, key(1)?, key(2)?, key(3)?, key(4)?],
        primary_mode: Some(Box::new(move || {
            site.current()
                .map(|p| p.mode)
                .map_err(|_| CoreError::StaleFence)
        })),
    };
    let backend = Backend::new(checked.workspace.clone(), key(0)?, 16).map_err(|_| invalid())?;
    let node =
        probes::Node::private(cfg.legacy_socket, LEGACY_UID, key(2)?).map_err(|_| invalid())?;
    drop(keys);
    let shutdown = CancellationToken::new();
    let app = compose_checked(
        store.clone(),
        checked,
        shutdown.clone(),
        &identity::local_hosts(cfg.address),
        identity::trust_proxy_from_env().map_err(|_| invalid())?,
    )
    .await
    .map_err(|_| invalid())?;
    verify_services(&app.public, &app.internal)?;
    let gateway = app
        .public
        .service::<Arc<Gateway>>()
        .map_err(|_| invalid())?;
    let ctx = app
        .public
        .service::<http::jobs::Authorization>()
        .map_err(|_| invalid())?
        .0
        .clone();
    let public = TcpListener::bind(cfg.address).await?;
    let (internal, _socket) = http::private_socket::bind("CORE_EDGE_INTERNAL_SOCKET").await?;
    let root = launch.base.join("run/probes");
    let (listener, _health) = inspect::bind(root.join("health.sock")).await?;
    let serving = serve_pair(
        shutdown.clone(),
        http::serve_tcp(public, crate::router(app.public.clone()), shutdown.clone()),
        http::serve(
            internal,
            crate::internal_router(app.internal),
            shutdown.clone(),
        ),
    );
    let gate = app
        .public
        .service::<crate::domains::dictation::Gate>()
        .map_err(|_| invalid())?;
    let site = launch.clone();
    let admission = launch.clone();
    let ready = async move { admission.current().map(|_| ()) };
    let server = async move {
        let call = Call {
            deadline: tokio::time::Instant::now() + Duration::from_secs(2),
            cancel: site.revoked.child_token(),
        };
        let fence = ctx.claim(&store, &call).await.map_err(|_| invalid())?;
        let (tx, updates) = tokio::sync::watch::channel(None);
        let inspect = inspect::Monitor {
            site: site.clone(),
            gateway: (*gateway).clone(),
            fence: fence.clone(),
            release: cfg.release.clone(),
            frozen: cfg.frozen.clone(),
            rounds: Default::default(),
            samples: tx,
        };
        let service = http::serve(listener, inspect.router(), shutdown.clone());
        let authority = probes::Authority {
            edge: store,
            context: ctx,
            fence,
        };
        let probes = async {
            if let Some(deadline) = site.deadline() {
                // A sealed window ends admission, not the live G service
                // permit. Shutdown and actual permit loss still revoke both.
                let stopping = site.revoked.child_token();
                let cut = probes::Cut {
                    permit: Permit {
                        revoked: stopping.clone(),
                        ..permit
                    },
                    primary: cfg.primary_wid,
                    release: cfg.release,
                    frozen: cfg.frozen,
                    probe_deadline_ms: Some(deadline),
                };
                let check = site.clone();
                let active = site.clone();
                let scope = core_domain::site::speech::Scope {
                    key: backend.key.clone(),
                    wid: cut.primary,
                    cut: cut.permit.cut_id,
                    epoch: cut.permit.cut_epoch,
                    release: cut.release.clone(),
                };
                let speech = Arc::new(probe_speech::Check {
                    scope,
                    authority: probes::Authority {
                        edge: authority.edge.clone(),
                        context: authority.context.clone(),
                        fence: authority.fence.clone(),
                    },
                    permits: gate.permits.clone(),
                    account_workspaces: gate.account_workspaces,
                    open: Box::new(move || {
                        active.phase() == core_domain::site::Phase::Open
                            && active
                                .current()
                                .is_ok_and(|p| p.mode == core_domain::site::Mode::Workspace)
                    }),
                });
                let Endpoint::Unix(socket) = backend.endpoint.clone() else {
                    return;
                };
                let socket = Arc::new(socket);
                let upgrade: probes::live::Upgrade = Arc::new(move |run| {
                    let (speech, socket) = (speech.clone(), socket.clone());
                    Box::pin(async move {
                        tokio::time::timeout(Duration::from_millis(2500), async {
                            let conn = tokio::net::UnixStream::connect(&*socket)
                                .await
                                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
                            speech.handshake(run, conn).await
                        })
                        .await
                        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?
                    })
                });
                let samples = probes::live::Samples::Site {
                    upgrade,
                    updates,
                    open: Arc::new(move || check.phase() == core_domain::site::Phase::Open),
                };
                let source = site.clone();
                let window: probes::ReadWindow = Arc::new(move || {
                    let observation = source.window()?;
                    probes::ProbeWindow::from_site(source.current().ok()?, observation)
                });
                let startup = crate::composition::probes::Startup {
                    cut,
                    window,
                    samples,
                    node,
                    authority,
                    workspace: backend,
                };
                let work = startup.serve(&root, site.uid, 0);
                tokio::pin!(work);
                let result = tokio::select! {
                    _=shutdown.cancelled()=>{stopping.cancel();site.temporary.cancel();work.await},
                    r=&mut work=>r
                };
                if result.is_err() {
                    eprintln!("temporary acceptance unavailable");
                }
            }
        };
        let (result, ()) = tokio::join!(serve_pair(shutdown.clone(), serving, service), probes);
        result
    };
    launch
        .guard(http::supervise_checked(
            &app.public,
            EDGE_JOBS,
            ready,
            server,
        ))
        .await
}
