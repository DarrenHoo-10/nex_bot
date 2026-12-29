//! CORE_SERVICE_MULTI_CONFIG points to private JSON. Control callers can
//! select a UUID and epoch, never a file, endpoint, credential or role.
use super::*;
use core_domain::site::account::{self, RouteMode};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Component, Path},
};
use zeroize::Zeroizing;

const DEFAULT_SHARED_POOL_MAX_CONNECTIONS: u32 = 20;
const MAX_SHARED_POOL_CONNECTIONS: u32 = 64;
const DEFAULT_SHARED_POOL_IDLE_TIMEOUT_SECS: u64 = 300;
const MAX_SHARED_POOL_IDLE_TIMEOUT_SECS: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub wid: Uuid,
    pub epoch: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    #[serde(default)]
    workspaces: Vec<Entry>,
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
    #[serde(default)]
    pub shared_database_url: Option<PathBuf>,
    #[serde(default)]
    pub shared_pool_max_connections: Option<u32>,
    #[serde(default)]
    pub shared_pool_idle_timeout_secs: Option<u64>,
    #[serde(default)]
    pub state_file: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: u64,
    workspace_core_id: String,
    forward_workspace_key: Option<String>,
    #[serde(default)]
    shared_db: bool,
}

struct SharedDbConfig {
    url: Zeroizing<String>,
    max_connections: u32,
    idle_timeout: Duration,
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
    shared_db: Option<SharedDbConfig>,
    shared_pool: tokio::sync::OnceCell<sqlx::PgPool>,
    job_concurrency: http::jobs::JobConcurrency,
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

fn valid_entry(entry: Entry) -> bool {
    !entry.wid.is_nil() && entry.epoch > 0 && entry.epoch <= i64::MAX as u64
}

pub(super) fn merge_workspaces(configured: &[Entry], persisted: &[Entry]) -> Vec<Entry> {
    let mut merged: Vec<Entry> = Vec::new();
    let mut index: HashMap<Uuid, usize> = HashMap::new();
    for &entry in configured.iter().chain(persisted.iter()) {
        if let Some(&pos) = index.get(&entry.wid) {
            if entry.epoch > merged[pos].epoch {
                merged[pos].epoch = entry.epoch;
            }
        } else {
            index.insert(entry.wid, merged.len());
            merged.push(entry);
        }
    }
    merged
}

pub(super) fn load_state_file(path: &Path) -> Result<Vec<Entry>> {
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path.file_name().is_none()
    {
        return Err(CoreError::Invalid);
    }
    private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
    match path.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(CoreError::Invalid),
        Ok(_) => {}
    }
    let state: StateFile = serde_json::from_str(&read(path)?).map_err(|_| CoreError::Invalid)?;
    if !state.workspaces.iter().copied().all(valid_entry) {
        return Err(CoreError::Invalid);
    }
    Ok(merge_workspaces(&[], &state.workspaces))
}

pub(super) fn write_state_file(path: &Path, entries: &[Entry]) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "state_file path must be absolute without parent traversal",
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state_file must have a parent directory",
        )
    })?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "state_file must have a file name",
        )
    })?;
    private_dir(parent).map_err(|_| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "state_file parent directory is not private",
        )
    })?;
    match path.symlink_metadata() {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "state_file target must be a regular non-symlink file",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o077 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "state_file permissions are too open",
                    ));
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let bytes = serde_json::to_vec_pretty(&StateFile {
        workspaces: entries.to_vec(),
    })
    .map_err(|err| io::Error::other(format!("serialize state_file: {err}")))?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}",
        name.to_string_lossy(),
        Uuid::new_v4()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub(super) fn load(path: &Path) -> Result<(MultiSettings, Arc<MultiWorkspaceHost>)> {
    private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
    let mut cfg: MultiSettings =
        serde_json::from_str(&read(path)?).map_err(|_| CoreError::Invalid)?;
    let max_connections = cfg
        .shared_pool_max_connections
        .unwrap_or(DEFAULT_SHARED_POOL_MAX_CONNECTIONS);
    let idle_timeout_secs = cfg
        .shared_pool_idle_timeout_secs
        .unwrap_or(DEFAULT_SHARED_POOL_IDLE_TIMEOUT_SECS);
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
        || !(1..=MAX_SHARED_POOL_CONNECTIONS).contains(&max_connections)
        || !(1..=MAX_SHARED_POOL_IDLE_TIMEOUT_SECS).contains(&idle_timeout_secs)
    {
        return Err(CoreError::Invalid);
    }
    private_dir(&cfg.workspaces_dir)?;
    let shared_db = if let Some(url_path) = cfg.shared_database_url.as_deref() {
        private_dir(url_path.parent().ok_or(CoreError::Invalid)?)?;
        let mut url = read(url_path)?;
        let len = url.trim_end_matches(['\r', '\n']).len();
        url.truncate(len);
        admission::validate_shared_workspace_url(&url, admission::has_pg_env())?;
        Some(SharedDbConfig {
            url,
            max_connections,
            idle_timeout: Duration::from_secs(idle_timeout_secs),
        })
    } else {
        None
    };
    let state = if let Some(state_path) = cfg.state_file.as_deref() {
        let persisted = load_state_file(state_path)?;
        cfg.workspaces = merge_workspaces(&cfg.workspaces, &persisted);
        Some((state_path.to_path_buf(), persisted))
    } else {
        None
    };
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
        shared_db,
        shared_pool: tokio::sync::OnceCell::new(),
        job_concurrency: http::jobs::JobConcurrency::for_pool_size(max_connections),
    };
    let host =
        MultiWorkspaceHost::new_with_state(Arc::new(directory), incoming, bridge, admin, state)?;
    Ok((cfg, host))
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

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            if let Some(pool) = self.shared_pool.get() {
                pool.close().await;
            }
        })
    }
}

impl Directory {
    async fn shared_pool(&self) -> Result<&sqlx::PgPool> {
        let cfg = self.shared_db.as_ref().ok_or(CoreError::Invalid)?;
        self.shared_pool
            .get_or_try_init(|| async {
                admission::validate_shared_workspace_url(&cfg.url, admission::has_pg_env())?;
                PgStore::connect_shared_pool(&cfg.url, cfg.max_connections, cfg.idle_timeout).await
            })
            .await
    }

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
        let permit = Permit {
            wid,
            cut_id: m.cut_id,
            cut_epoch: epoch,
            revoked,
        };
        let store = if m.shared_db {
            if self.shared_db.is_none() {
                return Err(CoreError::Invalid);
            }
            match &m.forward_workspace_key {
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
                    let pool = self.shared_pool().await?;
                    admission::check_shared_workspace_role(pool, &permit).await?;
                    PgStore::from_shared_pool(pool.clone(), permit)
                        .await?
                        .pin_shared_workspace(key, &m.workspace_core_id)
                        .await?
                }
                None if cfg!(feature = "local-compose") && !cfg!(feature = "account-canary") => {
                    let pool = self.shared_pool().await?;
                    admission::check_shared_workspace_role(pool, &permit).await?;
                    PgStore::from_shared_pool(pool.clone(), permit).await?
                }
                None => return Err(CoreError::Forbidden),
            }
        } else {
            let mut url = read(&dir.join("database_url"))?;
            let len = url.trim_end_matches(['\r', '\n']).len();
            url.truncate(len);
            // control.principal pins session_user to ONE wid. A PgStore and its
            // pool must be created per permit, never cloned from another slot.
            match &m.forward_workspace_key {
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
            }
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
        compose_checked_with_concurrency(
            store,
            settings,
            shutdown,
            self.job_concurrency.clone(),
        )
        .await
    }
}
