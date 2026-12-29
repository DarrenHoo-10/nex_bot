//! Site entrypoint. No URL credentials or development listeners.
use super::*;
use crate::http::site::Launch;
use axum::http::StatusCode;
use core_domain::site::{Phase, Role, config::Workspace};
fn invalid() -> io::Error {
    io::Error::other("W site admission failed")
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
    let launch = Launch::load(Role::Workspace)?;
    let cfg: Workspace = launch.config()?;
    if !cfg.valid(&launch.base, launch.permit) {
        return Err(invalid());
    }
    launch.release(&cfg.release, None)?;
    launch.listener("CORE_SERVICE_SOCKET", &cfg.socket)?;
    launch.postgres(&cfg.postgres)?;
    launch.peer_socket(&cfg.edge_socket, launch.peer_uid(Role::Edge)?, 0o660)?;
    let keys = launch.keys([
        &cfg.g_to_w_key,
        &cfg.w_to_g_key,
        &cfg.bridge_key,
        &cfg.root_key,
    ])?;
    let key = |n: usize| Key::new(&keys[n]).map_err(|_| invalid());
    let root = &keys[3];
    let permit = Permit {
        wid: cfg.wid,
        cut_id: cfg.cut_id,
        cut_epoch: cfg.cut_epoch,
        revoked: launch.revoked.clone(),
    };
    let store = PgStore::connect_site(
        &cfg.postgres,
        Role::Workspace,
        permit,
        &cfg.workspace_core_id,
    )
    .await
    .map_err(|_| invalid())?;

    let cipher = || WorkspaceCipher::from_root(root, None).map_err(|_| invalid());
    let vault = || VaultKey::from_root(root, None).map_err(|_| invalid());
    let settings = Settings {
        protection: core_store::domains::identity::protection::ProtectionLog::pending(
            &cfg.protection,
            cfg.cut_id,
            cfg.wid,
            false,
        )
        .map_err(|_| invalid())?,
        auth: WorkspaceAuth {
            store: store.clone(),
            wid: cfg.wid,
            epoch: cfg.cut_epoch,
            incoming: key(0)?,
            outgoing: key(1)?,
            endpoint: EdgeEndpoint::Unix(cfg.edge_socket),
        },
        bridge: key(2)?,
        public_core: cfg.public_core_id,
        workspace_core: cfg.workspace_core_id.clone(),
        origin: cfg.origin,
        cipher: cipher()?,
        files_key: cipher()?,
        vault: vault()?,
        channel_keys: ChannelKeys::from_root(root).map_err(|_| invalid())?,
        shared_feishu: Shared::reservation(cfg.shared_feishu, cfg.shared_feishu_app_id)
            .map_err(|_| invalid())?,
        apple: push::from_environment(store.clone(), cipher()?, cipher()?, vault()?),
        collector: domains::cli_environment::stats::Client::from_env().map_err(|_| invalid())?,
    };
    drop(keys);
    let shutdown = CancellationToken::new();
    let Application { state, router } = compose_checked(store.clone(), settings, shutdown.clone())
        .await
        .map_err(|_| invalid())?;
    verify_services(&state)?;
    let auth = state
        .service::<Arc<WorkspaceAuth>>()
        .map_err(|_| invalid())?;
    let ctx = state
        .service::<http::jobs::Authorization>()
        .map_err(|_| invalid())?
        .0
        .clone();
    let devices = state
        .service::<domains::devices::Gateway>()
        .map_err(|_| invalid())?;
    let dictation = state
        .service::<domains::dictation::Dictation>()
        .map_err(|_| invalid())?;
    let (listener, _socket) = http::private_socket::bind("CORE_SERVICE_SOCKET").await?;
    // supervise_with activates the registered writer before polling server.
    let reaper = state
        .service::<core_runner::supervisor::Reaper>()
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
        let current = site.clone();
        let voice = site.clone();
        let speech = crate::site_speech::SiteSpeech {
            scope: core_domain::site::speech::Scope {
                key: auth.incoming.clone(),
                cut: fence.cut_id(),
                epoch: fence.cut_epoch(),
                wid: auth.wid,
                release: cfg.release.clone(),
            },
            store: store.clone(),
            context: ctx.clone(),
            fence: fence.clone(),
            permits: dictation.permits.clone(),
            account_workspaces: dictation.account_workspaces,
            open: Box::new(move || voice.phase() == Phase::Open),
        };
        let check = crate::workspace_health::Service {
            boot: site.permit.boot,
            base: site.base.to_str().ok_or_else(invalid)?.to_owned(),
            reaper,
            store,
            context: ctx,
            fence: fence.clone(),
            key: auth.incoming.clone(),
            core_id: cfg.workspace_core_id,
            release: cfg.release,
            allowed: Box::new(move || current.current().is_ok()),
        };
        let mut router = router.merge(check.router());
        if site.deadline().is_some() {
            router = router.merge(speech.router());
            router =
                crate::composition::probes::attach(router, &auth, fence, Checks { devices, site })
                    .map_err(|_| invalid())?;
        }
        http::serve(listener, router, shutdown).await
    };
    launch.guard(Application::run(&state, ready, server)).await
}

struct Checks {
    devices: Arc<domains::devices::Gateway>,
    site: Launch,
}
impl crate::probes::SiteChecks for Checks {
    fn allowed(&self, cleanup: bool) -> bool {
        match self.site.phase() {
            Phase::Open => true,
            Phase::Closing => cleanup,
            Phase::Closed => false,
        }
    }
    fn checked_connected(&self) -> std::result::Result<u64, StatusCode> {
        self.devices
            .ready_count()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
    async fn handshake(&self) -> std::result::Result<u16, StatusCode> {
        // A WebSocket Upgrade must use the signed private GET path.
        Err(StatusCode::METHOD_NOT_ALLOWED)
    }
}
