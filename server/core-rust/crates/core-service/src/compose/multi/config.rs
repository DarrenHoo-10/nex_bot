//! CORE_SERVICE_MULTI_CONFIG points to private JSON. Control callers can
//! select a UUID and epoch, never a file, endpoint, credential or role.
use super::*;
use core_domain::site::account::{self, RouteMode};
use std::{
    io::Read,
    path::{Component, Path},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub wid: Uuid,
    pub epoch: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MultiSettings {
    pub listen: SocketAddr,
    pub admin_listen: SocketAddr,
    edge_internal: SocketAddr,
    core_id: String,
    origin: String,
    g_to_w: PathBuf,
    w_to_g: PathBuf,
    bridge: PathBuf,
    admin_key: PathBuf,
    workspaces_dir: PathBuf,
    #[serde(default)]
    pub workspaces: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    workspace_core_id: String,
    forward_workspace_key: Option<String>,
}

struct Directory {
    base: PathBuf,
    incoming: Key,
    outgoing: Key,
    bridge: Key,
    admin: Key,
    listen: SocketAddr,
    edge: SocketAddr,
    core_id: String,
    origin: String,
}

fn private_dir(path: &Path) -> Result<()> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(CoreError::Invalid);
    }
    for parent in path.ancestors() {
        if !parent
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && !m.is_symlink())
        {
            return Err(CoreError::Invalid);
        }
    }
    admission::check_private_entry(path, true)
}

fn read(path: &Path) -> Result<Zeroizing<String>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut data = Zeroizing::new(String::new());
    admission::open_private(path)?
        .take(LIMIT + 1)
        .read_to_string(&mut data)
        .map_err(|_| CoreError::Invalid)?;
    if data.len() as u64 > LIMIT {
        return Err(CoreError::Invalid);
    }
    Ok(data)
}

pub(super) fn load(path: &Path) -> Result<(MultiSettings, Arc<MultiWorkspaceHost>)> {
    private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
    let cfg: MultiSettings = serde_json::from_str(&read(path)?).map_err(|_| CoreError::Invalid)?;
    let endpoints = [cfg.listen, cfg.admin_listen, cfg.edge_internal];
    if !matches!(account::route_mode()?, RouteMode::Plain | RouteMode::Canary)
        || [
            "CORE_SERVICE_CONFIG",
            "CORE_SERVICE_SOCKET",
            "CORE_CANARY_WORKSPACE_KEY",
        ]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
        || !(admission::origin(&cfg.origin) || cfg.origin == "https://bot.nexorai.com.cn")
        || cfg.core_id.trim().is_empty()
        || !endpoints.iter().copied().all(admission::endpoint)
        || endpoints
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != 3
    {
        return Err(CoreError::Invalid);
    }
    private_dir(&cfg.workspaces_dir)?;
    let key = |path: &Path| {
        private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
        admission::key(path).map(|p| p.0)
    };
    let incoming = key(&cfg.g_to_w)?;
    let outgoing = key(&cfg.w_to_g)?;
    let admin = key(&cfg.admin_key)?;
    let bridge = key(&cfg.bridge)?;
    if [&incoming, &bridge, &admin]
        .iter()
        .any(|k| k.same_as(&outgoing))
    {
        return Err(CoreError::Invalid);
    }
    let directory = Directory {
        base: cfg.workspaces_dir.clone(),
        listen: cfg.listen,
        edge: cfg.edge_internal,
        origin: cfg.origin.clone(),
        core_id: cfg.core_id.clone(),
        incoming: incoming.clone(),
        outgoing,
        bridge: bridge.clone(),
        admin: admin.clone(),
    };
    Ok((
        cfg,
        MultiWorkspaceHost::new(Arc::new(directory), incoming, bridge, admin)?,
    ))
}

impl Factory for Directory {
    fn prepare(
        &self,
        entry: Entry,
        revoked: CancellationToken,
        shutdown: CancellationToken,
    ) -> BoxFuture<'_, Result<Application>> {
        Box::pin(self.assemble(entry, revoked, shutdown))
    }
}

impl Directory {
    async fn assemble(
        &self,
        entry: Entry,
        revoked: CancellationToken,
        shutdown: CancellationToken,
    ) -> Result<Application> {
        let Entry { wid, epoch } = entry;
        let dir = self.base.join(wid.to_string());
        private_dir(&self.base)?;
        private_dir(&dir)?;
        let m: Manifest = serde_json::from_str(&read(&dir.join("workspace.json"))?)
            .map_err(|_| CoreError::Invalid)?;
        if m.wid != wid
            || m.cut_epoch != epoch
            || m.cut_id.is_nil()
            || m.cut_id == wid
            || m.workspace_core_id.trim().is_empty()
        {
            return Err(CoreError::Invalid);
        }
        let protection = dir.join("protection");
        private_dir(&protection)?;
        let (master, root) = admission::key(&dir.join("workspace_key"))?;
        if [&self.incoming, &self.outgoing, &self.bridge, &self.admin]
            .iter()
            .any(|k| k.same_as(&master))
        {
            return Err(CoreError::Invalid);
        }
        let mut url = read(&dir.join("database_url"))?;
        let len = url.trim_end_matches(['\r', '\n']).len();
        url.truncate(len);
        // control.principal pins session_user to ONE wid. A PgStore and its
        // pool must be created per permit, never cloned from another slot.
        let permit = Permit {
            wid,
            cut_id: m.cut_id,
            cut_epoch: epoch,
            revoked,
        };
        let store = match &m.forward_workspace_key {
            Some(key) => {
                admission::validate_unified_workspace(
                    key,
                    &admission::ForwardWorkspaceConfig {
                        addr: self.listen,
                        edge_internal: self.edge,
                        wid,
                        cut_id: m.cut_id,
                        cut_epoch: epoch,
                        core_id: &self.core_id,
                        workspace_core_id: &m.workspace_core_id,
                        origin: &self.origin,
                        has_shared_feishu: false,
                    },
                )?;
                admission::connect_unified_workspace(url, permit, key)
                    .await?
                    .pin_forward_workspace(key, &m.workspace_core_id)
                    .await?
            }
            None if cfg!(feature = "local-compose") && !cfg!(feature = "account-canary") => {
                admission::connect_scoped(
                    url,
                    permit,
                    admission::Process::Workspace,
                    RouteMode::Plain,
                )
                .await?
            }
            None => return Err(CoreError::Forbidden),
        };
        let settings = Settings {
            protection: core_store::domains::identity::protection::ProtectionLog::pending(
                &protection,
                m.cut_id,
                wid,
                false,
            )?,
            auth: WorkspaceAuth {
                store: store.clone(),
                wid,
                epoch,
                incoming: self.incoming.clone(),
                outgoing: self.outgoing.clone(),
                endpoint: EdgeEndpoint::Loopback(self.edge),
            },
            bridge: self.bridge.clone(),
            public_core: self.core_id.clone(),
            workspace_core: m.workspace_core_id,
            origin: self.origin.clone(),
            cipher: WorkspaceCipher::from_root(&*root, None)?,
            files_key: WorkspaceCipher::from_root(&*root, None)?,
            vault: VaultKey::from_root(&*root, None)?,
            channel_keys: ChannelKeys::from_root(&*root)?,
            shared_feishu: None,
            apple: push::from_environment(
                store.clone(),
                WorkspaceCipher::from_root(&*root, None)?,
                WorkspaceCipher::from_root(&*root, None)?,
                VaultKey::from_root(&*root, None)?,
            ),
            collector: domains::cli_environment::stats::Client::from_env()?,
        };
        compose_checked(store, settings, shutdown).await
    }
}
