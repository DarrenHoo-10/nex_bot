//! Local smoke setup only. The actual W/G lease is taken by supervise_with
//! after admission. This probe is READ ONLY and cannot claim a workspace.
use core_domain::{CoreError, Result, domains::identity::Key};
use core_store::postgres::{Permit, PgStore};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Component, Path},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub fn endpoint(addr: SocketAddr) -> bool {
    addr.ip().is_loopback() && addr.port() != 0
}

#[cfg(unix)]
pub fn private_address(variable: &str, peers: &[Option<&Path>]) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let local = std::env::var_os(variable).map(std::path::PathBuf::from);
    let mut paths = std::collections::HashSet::new();
    for path in peers.iter().copied().flatten().chain(local.as_deref()) {
        let parent = path
            .parent()
            .filter(|dir| dir.is_absolute())
            .ok_or(CoreError::Invalid)?;
        let metadata = parent.symlink_metadata().map_err(|_| CoreError::Invalid)?;
        if !metadata.is_dir()
            || metadata.mode() & 0o027 != 0
            || !paths.insert((
                metadata.dev(),
                metadata.ino(),
                path.file_name().ok_or(CoreError::Invalid)?,
            ))
        {
            return Err(CoreError::Invalid);
        }
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(CoreError::Invalid),
        }
    }
    Ok(())
}

pub fn deployment_origin(value: &str) -> bool {
    if cfg!(feature = "account-canary") {
        value == "https://bot.nexorai.com.cn"
    } else {
        origin(value)
    }
}

pub fn origin(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.origin().ascii_serialization() == value
            && url.port_or_known_default().is_some_and(|port| port != 0)
            && url.host_str().is_some_and(loopback)
    })
}

fn loopback(host: &str) -> bool {
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn test_name(name: &str) -> bool {
    (name.starts_with("test_") || name.ends_with("_test"))
        && name.len() > 5
        && name.len() <= 63
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_url(raw: &str, pg_env: bool) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let name = url.path().strip_prefix('/').ok_or(CoreError::Invalid)?;
    if pg_env
        || !matches!(url.scheme(), "postgres" | "postgresql")
        || !url.host_str().is_some_and(loopback)
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.chars().any(|c| c.is_control() || c == '\\')
        || !raw.ends_with(url.path())
        || !test_name(name)
    {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignupPorts {
    pub edge_public: SocketAddr,
    pub workspace: SocketAddr,
    pub edge_internal: SocketAddr,
    pub node: SocketAddr,
    pub issuer: SocketAddr,
}

pub fn valid_signup_slot(slot: &str) -> Option<u16> {
    if slot.len() != 4 || !slot.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = slot.parse::<u16>().ok()?;
    (1..=999).contains(&num).then_some(num)
}

pub fn signup_ports(slot: &str) -> Result<SignupPorts> {
    let num = valid_signup_slot(slot).ok_or(CoreError::Invalid)?;
    let base = 20_000_u16
        .checked_add(num.checked_mul(5).ok_or(CoreError::Invalid)?)
        .ok_or(CoreError::Invalid)?;
    let at = |offset: u16| SocketAddr::from(([127, 0, 0, 1], base + offset));
    Ok(SignupPorts {
        edge_public: at(1),
        workspace: at(2),
        edge_internal: at(3),
        node: at(4),
        issuer: at(5),
    })
}

fn valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

const RESERVED_NON_FORWARD_PORTS: &[u16] = &[8799, 18901, 18907, 56434];

fn is_signup_port_range(port: u16) -> bool {
    (20_006..=25_000).contains(&port)
}

fn is_reserved_non_forward_port(port: u16) -> bool {
    RESERVED_NON_FORWARD_PORTS.contains(&port) || is_signup_port_range(port)
}

/// Validates loopback port placement for formal forward-migrated `G` (`nxf1`).
/// Public ingress MUST sit in the dedicated migrated range `25101..=25999` on
/// `127.0.0.1`; internal/peer endpoints must be loopback, pairwise distinct,
/// and never collide with Node (`8799`), `nxc1` (`18901`), `nxf1` gate (`18907`),
/// canary PG (`56434`), or `nxc2` signup slots (`20006..=25000`).
pub fn validate_forward_edge_ports(
    public: SocketAddr,
    internal: SocketAddr,
    workspace: SocketAddr,
    node: SocketAddr,
    issuer: SocketAddr,
) -> Result<()> {
    let endpoints = [public, internal, workspace, node, issuer];
    if !endpoints.iter().copied().all(endpoint)
        || endpoints
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != endpoints.len()
    {
        return Err(CoreError::Invalid);
    }
    if !public.ip().is_ipv4() || !core_domain::site::account::is_forward_edge_port(public.port()) {
        return Err(CoreError::Forbidden);
    }
    for peer in [internal, workspace, node, issuer] {
        if is_reserved_non_forward_port(peer.port())
            || core_domain::site::account::is_forward_edge_port(peer.port())
        {
            return Err(CoreError::Forbidden);
        }
    }
    Ok(())
}

pub(super) fn has_pg_env() -> bool {
    std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    })
}

pub(super) fn validate_shared_workspace_url(raw: &str, pg_env: bool) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let db = url.path().strip_prefix('/').ok_or(CoreError::Invalid)?;
    let user = url.username();
    if pg_env
        || !matches!(url.scheme(), "postgres" | "postgresql")
        || !url.host_str().is_some_and(loopback)
        || url.port().is_none_or(|p| p == 0)
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.chars().any(|c| c.is_control() || c == '\\')
        || !raw.ends_with(url.path())
        || db.is_empty()
        || db.len() > 63
        || !db
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        || user.is_empty()
        || url.password().is_none_or(str::is_empty)
        || user == "postgres"
        || user == "nex_edge"
        || user.ends_with("_import")
        || user.ends_with("_shadow")
        || user.ends_with("_admin")
    {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

fn validate_forward_url(raw: &str, pg_env: bool, cut_id: Uuid, process: Process) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let db = url.path().strip_prefix('/').ok_or(CoreError::Invalid)?;
    let expected_db = format!("nexbot_{}", cut_id.simple());
    let user = url.username();
    if pg_env
        || cut_id.is_nil()
        || !matches!(url.scheme(), "postgres" | "postgresql")
        || !url.host_str().is_some_and(loopback)
        || url.port().is_none_or(|p| p == 0)
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.chars().any(|c| c.is_control() || c == '\\')
        || !raw.ends_with(url.path())
        || db != expected_db
        || user.is_empty()
        || url.password().is_none_or(str::is_empty)
        || user == "postgres"
        || user.ends_with("_import")
        || user.ends_with("_shadow")
        || user.ends_with("_admin")
    {
        return Err(CoreError::Invalid);
    }
    if matches!(process, Process::Edge(_)) && user == "nex_workspace" {
        return Err(CoreError::Forbidden);
    }
    if matches!(process, Process::Workspace) && user == "nex_edge" {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}

fn validate_forward_env(
    canary: bool,
    workspace_key: &str,
    get: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if !canary {
        return Err(CoreError::Forbidden);
    }
    if !core_domain::site::account::valid_workspace_key(workspace_key) {
        return Err(CoreError::Invalid);
    }
    for forbidden in [
        "CORE_CANARY_SLOT",
        "CORE_CANARY_EMAIL_SHA256",
        "CORE_CANARY_WORKSPACE_KEY",
    ] {
        if get(forbidden).is_some() {
            return Err(CoreError::Forbidden);
        }
    }
    Ok(())
}

pub struct ForwardWorkspaceConfig<'a> {
    pub addr: SocketAddr,
    pub edge_internal: SocketAddr,
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub core_id: &'a str,
    pub workspace_core_id: &'a str,
    pub origin: &'a str,
    pub has_shared_feishu: bool,
}

fn validate_forward_workspace_fields(
    workspace_key: &str,
    cfg: &ForwardWorkspaceConfig<'_>,
) -> Result<()> {
    if !core_domain::site::account::valid_workspace_key(workspace_key)
        || !endpoint(cfg.addr)
        || !endpoint(cfg.edge_internal)
        || cfg.addr == cfg.edge_internal
        || is_reserved_non_forward_port(cfg.addr.port())
        || is_reserved_non_forward_port(cfg.edge_internal.port())
        || core_domain::site::account::is_forward_edge_port(cfg.addr.port())
        || core_domain::site::account::is_forward_edge_port(cfg.edge_internal.port())
        || cfg.origin != "https://bot.nexorai.com.cn"
        || cfg.wid.is_nil()
        || cfg.cut_id.is_nil()
        || cfg.wid == cfg.cut_id
        || cfg.cut_epoch == 0
        || cfg.core_id.trim().is_empty()
        || cfg.core_id != cfg.core_id.trim()
        || cfg.core_id == "personal"
        || cfg.core_id.chars().any(char::is_control)
        || cfg.workspace_core_id.trim().is_empty()
        || cfg.workspace_core_id != cfg.workspace_core_id.trim()
        || cfg.workspace_core_id == "personal"
        || cfg.workspace_core_id.chars().any(char::is_control)
        || cfg.has_shared_feishu
    {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}

fn validate_forward_workspace_inner(
    canary: bool,
    workspace_key: &str,
    cfg: &ForwardWorkspaceConfig<'_>,
    get: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    validate_forward_env(canary, workspace_key, &get)?;
    validate_forward_workspace_fields(workspace_key, cfg)
}

pub fn validate_forward_workspace(
    workspace_key: &str,
    cfg: &ForwardWorkspaceConfig<'_>,
) -> Result<()> {
    validate_forward_workspace_inner(
        cfg!(feature = "account-canary"),
        workspace_key,
        cfg,
        |name| std::env::var(name).ok(),
    )
}

/// Multi-workspace host runs in unified Plain mode without a single-account
/// CORE_FORWARD_WORKSPACE_KEY env var, while keeping every forward safety check.
pub(super) fn validate_unified_workspace(
    workspace_key: &str,
    cfg: &ForwardWorkspaceConfig<'_>,
) -> Result<()> {
    validate_forward_workspace_fields(workspace_key, cfg)
}

fn canary_database_name(db: &str, strict_hex: bool) -> bool {
    if !strict_hex {
        return db.starts_with("test_canary_");
    }
    db.strip_prefix("test_canary_").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    })
}

fn validate_canary_url(raw: &str, process: Process, slot: Option<&str>) -> Result<()> {
    let url = reqwest::Url::parse(raw).map_err(|_| CoreError::Invalid)?;
    let db = url.path().trim_start_matches('/');
    let suffix = if matches!(process, Process::Edge(_)) {
        "edge"
    } else {
        "second"
    };
    let expected_user = match slot {
        Some(slot) => {
            valid_signup_slot(slot).ok_or(CoreError::Invalid)?;
            if !canary_database_name(db, true) || url.password().is_none_or(str::is_empty) {
                return Err(CoreError::Invalid);
            }
            format!("{db}_s{slot}_{suffix}")
        }
        None => {
            if !canary_database_name(db, false) {
                return Err(CoreError::Invalid);
            }
            format!("{db}_{suffix}")
        }
    };
    if url.host_str() != Some("127.0.0.1")
        || url.port() != Some(56434)
        || url.username() != expected_user
    {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

fn pool_size(process: Process, slot: Option<&str>) -> u32 {
    match (process, slot.is_some()) {
        (Process::Edge(_), true) => 3,
        (Process::Workspace, true) => 4,
        (Process::Edge(_), false) => 6,
        (Process::Workspace, false) => 8,
    }
}

fn validate_signup_env(
    process: Process,
    slot: &str,
    get: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    let ports = signup_ports(slot)?;
    if get("CORE_CANARY_WORKSPACE_KEY").is_some() {
        return Err(CoreError::Forbidden);
    }
    match process {
        Process::Edge(issuer) => {
            if issuer != ports.issuer {
                return Err(CoreError::Invalid);
            }
            let email = get("CORE_CANARY_EMAIL_SHA256").ok_or(CoreError::Forbidden)?;
            if !valid_sha256_hex(&email) {
                return Err(CoreError::Invalid);
            }
        }
        Process::Workspace => {
            if get("CORE_CANARY_EMAIL_SHA256").is_some()
                || get("CORE_CANARY_APNS_SINGLE_OWNER").is_some()
                || [
                    "NEXBOT_APNS_KEY_FILE",
                    "NEXBOT_APNS_KEY_ID",
                    "NEXBOT_APNS_TEAM_ID",
                    "NEXBOT_APNS_TOPIC",
                ]
                .iter()
                .any(|name| get(name).is_some())
            {
                return Err(CoreError::Forbidden);
            }
        }
    }
    Ok(())
}

pub struct SignupWorkspaceConfig<'a> {
    pub config_path: &'a Path,
    pub addr: SocketAddr,
    pub edge_internal: SocketAddr,
    #[cfg(unix)]
    pub edge_internal_socket: Option<&'a Path>,
    pub wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub core_id: &'a str,
    pub workspace_core_id: &'a str,
    pub origin: &'a str,
    pub incoming: &'a Path,
    pub outgoing: &'a Path,
    pub bridge: &'a Path,
    pub workspace_key: &'a Path,
    pub protection: &'a Path,
    pub has_shared_feishu: bool,
}

fn no_parent_dir(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

pub(super) fn check_private_entry(path: &Path, expect_dir: bool) -> Result<()> {
    let meta = path.symlink_metadata().map_err(|_| CoreError::Invalid)?;
    if meta.file_type().is_symlink()
        || (expect_dir && !meta.is_dir())
        || (!expect_dir && !meta.is_file())
    {
        return Err(CoreError::Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(CoreError::Invalid);
        }
    }
    Ok(())
}

fn validate_signup_workspace_paths(slot: &str, cfg: &SignupWorkspaceConfig<'_>) -> Result<()> {
    if !no_parent_dir(cfg.config_path)
        || cfg.config_path.file_name().and_then(|n| n.to_str()) != Some("workspace.json")
    {
        return Err(CoreError::Invalid);
    }
    check_private_entry(cfg.config_path, false)?;
    let state_dir = cfg.config_path.parent().ok_or(CoreError::Invalid)?;
    if state_dir.file_name().and_then(|n| n.to_str()) != Some("state") {
        return Err(CoreError::Invalid);
    }
    check_private_entry(state_dir, true)?;
    let slot_dir = state_dir.parent().ok_or(CoreError::Invalid)?;
    if slot_dir.file_name().and_then(|n| n.to_str()) != Some(slot) {
        return Err(CoreError::Invalid);
    }
    check_private_entry(slot_dir, true)?;
    let signup_dir = slot_dir.parent().ok_or(CoreError::Invalid)?;
    if signup_dir.file_name().and_then(|n| n.to_str()) != Some("signup") {
        return Err(CoreError::Invalid);
    }
    check_private_entry(signup_dir, true)?;

    let canon_slot = std::fs::canonicalize(slot_dir).map_err(|_| CoreError::Invalid)?;
    if canon_slot.file_name().and_then(|n| n.to_str()) != Some(slot)
        || canon_slot
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            != Some("signup")
    {
        return Err(CoreError::Invalid);
    }
    let canon_state = canon_slot.join("state");
    for (path, expected) in [
        (cfg.incoming, "g_to_w"),
        (cfg.outgoing, "w_to_g"),
        (cfg.bridge, "bridge"),
        (cfg.workspace_key, "workspace_key"),
    ] {
        if !no_parent_dir(path) || path != state_dir.join(expected) {
            return Err(CoreError::Invalid);
        }
        check_private_entry(path, false)?;
        let resolved = std::fs::canonicalize(path).map_err(|_| CoreError::Invalid)?;
        if !resolved.starts_with(&canon_state)
            || resolved.file_name().and_then(|n| n.to_str()) != Some(expected)
        {
            return Err(CoreError::Invalid);
        }
    }

    let run_dir = slot_dir.join("run");
    if !no_parent_dir(cfg.protection) || cfg.protection != run_dir.join("protection") {
        return Err(CoreError::Invalid);
    }
    check_private_entry(&run_dir, true)?;
    check_private_entry(cfg.protection, true)?;
    let resolved_protection =
        std::fs::canonicalize(cfg.protection).map_err(|_| CoreError::Invalid)?;
    if resolved_protection != canon_slot.join("run").join("protection") {
        return Err(CoreError::Invalid);
    }
    Ok(())
}

fn validate_signup_workspace_inner(
    canary: bool,
    slot: &str,
    cfg: &SignupWorkspaceConfig<'_>,
    get: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    if !canary {
        return Err(CoreError::Forbidden);
    }
    let ports = signup_ports(slot)?;
    validate_signup_env(Process::Workspace, slot, &get)?;
    #[cfg(unix)]
    if get("CORE_SERVICE_SOCKET").is_some() || cfg.edge_internal_socket.is_some() {
        return Err(CoreError::Invalid);
    }
    let workspace_core_uuid =
        Uuid::parse_str(cfg.workspace_core_id).map_err(|_| CoreError::Invalid)?;
    if cfg.addr != ports.workspace
        || cfg.edge_internal != ports.edge_internal
        || cfg.origin != "https://bot.nexorai.com.cn"
        || cfg.wid.is_nil()
        || cfg.cut_id.is_nil()
        || cfg.wid == cfg.cut_id
        || cfg.cut_epoch != 1
        || cfg.core_id.trim().is_empty()
        || cfg.core_id != cfg.core_id.trim()
        || workspace_core_uuid.is_nil()
        || workspace_core_uuid.to_string() != cfg.workspace_core_id
        || cfg.workspace_core_id == cfg.core_id
        || cfg.workspace_core_id == "personal"
        || workspace_core_uuid == cfg.wid
        || workspace_core_uuid == cfg.cut_id
        || cfg.has_shared_feishu
    {
        return Err(CoreError::Invalid);
    }
    validate_signup_workspace_paths(slot, cfg)
}

pub fn validate_signup_workspace(slot: &str, cfg: &SignupWorkspaceConfig<'_>) -> Result<()> {
    validate_signup_workspace_inner(cfg!(feature = "account-canary"), slot, cfg, |name| {
        std::env::var(name).ok()
    })
}

#[derive(Clone, Copy)]
pub enum Process {
    Edge(SocketAddr),
    Workspace,
}

async fn check_role(pool: &PgPool, wid: Uuid, process: Process, slot: Option<&str>) -> Result<()> {
    let mut tx = pool.begin().await.map_err(|_| CoreError::Busy)?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let role = match process {
        Process::Edge(_) => "edge",
        Process::Workspace => "runtime",
    };
    let allowed: bool = sqlx::query_scalar("SELECT control.allowed($1,ARRAY[$2::text])")
        .bind(wid)
        .bind(role)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| CoreError::Forbidden)?;
    if !allowed {
        return Err(CoreError::Forbidden);
    }
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(wid.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let valid=match process {
        Process::Edge(issuer)=>sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM control.identity_provider WHERE wid=$1 AND id=1 AND base_url=$2)"
        ).bind(wid).bind(if cfg!(feature="account-canary") { core_domain::site::config::ISSUER.to_owned() } else { format!("http://{issuer}") }).fetch_one(&mut *tx).await,
        Process::Workspace if slot.is_some()=>sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM app.sync_head WHERE wid=$1)
              AND EXISTS(SELECT FROM app.users WHERE wid=$1 AND id='local-owner' AND status='active')
              AND EXISTS(SELECT FROM app.memberships WHERE wid=$1 AND workspace_id='personal' AND user_id='local-owner' AND status='active')"
        ).bind(wid).fetch_one(&mut *tx).await,
        Process::Workspace=>sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM app.sync_head WHERE wid=$1)"
        ).bind(wid).fetch_one(&mut *tx).await,
    };
    if !valid.map_err(|_| CoreError::Invalid)? {
        return Err(CoreError::Invalid);
    }
    tx.rollback().await.map_err(|_| CoreError::Internal)
}

async fn check_forward_role(
    pool: &PgPool,
    permit: &Permit,
    process: Process,
    workspace_key: &str,
) -> Result<()> {
    let mut tx = pool.begin().await.map_err(|_| CoreError::Busy)?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let role = match process {
        Process::Edge(_) => "edge",
        Process::Workspace => "runtime",
    };
    let expected_db = format!("nexbot_{}", permit.cut_id.simple());
    let base_ok: bool = sqlx::query_scalar(
        "SELECT current_database()=$1
          AND current_user=session_user
          AND NOT pg_is_in_recovery()
          AND EXISTS(SELECT FROM pg_roles r WHERE r.rolname=current_user AND NOT r.rolsuper AND NOT r.rolbypassrls)
          AND control.allowed($2,ARRAY[$3::text])
          AND NOT control.import_open($2)
          AND NOT (CASE WHEN to_regclass('control.signup_slot') IS NOT NULL
                   THEN has_table_privilege(current_user,to_regclass('control.signup_slot'),'SELECT')
                   ELSE false END)
          AND NOT (CASE WHEN to_regclass('control.forward_stream') IS NOT NULL
                   THEN has_table_privilege(current_user,to_regclass('control.forward_stream'),'SELECT')
                   ELSE false END)",
    )
    .bind(&expected_db)
    .bind(permit.wid)
    .bind(role)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| CoreError::Forbidden)?;
    if !base_ok {
        return Err(CoreError::Forbidden);
    }
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(permit.wid.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    match process {
        Process::Edge(_) => {
            let subject: String = sqlx::query_scalar(
                "SELECT e.subject FROM control.identity_provider p
                 JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
                 WHERE p.wid=$1 AND p.id=1 AND p.connected AND p.base_url=$2
                   AND e.issuer=$2 AND e.user_id='local-owner' AND e.status='active' AND e.revoked_at IS NULL
                   AND NOT EXISTS(SELECT FROM control.deleted_subjects WHERE wid=$1)",
            )
            .bind(permit.wid)
            .bind(core_domain::site::config::ISSUER)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| CoreError::Forbidden)?
            .ok_or(CoreError::Forbidden)?;
            let derived = core_domain::site::account::workspace_key_for_identity(
                core_domain::site::config::ISSUER,
                &subject,
            )?;
            if derived != workspace_key {
                return Err(CoreError::Forbidden);
            }
        }
        Process::Workspace => {
            let ok: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.sync_head WHERE wid=$1)
                  AND (SELECT count(*) FROM app.users WHERE wid=$1)=1
                  AND EXISTS(SELECT FROM app.users WHERE wid=$1 AND id='local-owner' AND status='active')
                  AND EXISTS(SELECT FROM app.memberships WHERE wid=$1 AND workspace_id='personal' AND user_id='local-owner' AND status='active')
                  AND NOT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$1)
                  AND NOT EXISTS(SELECT FROM app.stock_finance_bindings WHERE wid=$1)",
            )
            .bind(permit.wid)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| CoreError::Forbidden)?;
            if !ok {
                return Err(CoreError::Forbidden);
            }
        }
    }
    tx.rollback().await.map_err(|_| CoreError::Internal)
}

pub(super) async fn check_shared_workspace_role(pool: &PgPool, permit: &Permit) -> Result<()> {
    let mut tx = pool.begin().await.map_err(|_| CoreError::Busy)?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let base_ok: bool = sqlx::query_scalar(
        "SELECT current_user=session_user
          AND NOT pg_is_in_recovery()
          AND EXISTS(SELECT FROM pg_catalog.pg_roles r WHERE r.rolname=current_user AND NOT r.rolsuper AND NOT r.rolbypassrls)
          AND control.allowed($1,ARRAY['runtime'::text])
          AND NOT control.allowed($1,ARRAY['edge'::text])
          AND NOT control.import_open($1)
          AND NOT (CASE WHEN to_regclass('control.signup_slot') IS NOT NULL
                   THEN has_table_privilege(current_user,to_regclass('control.signup_slot'),'SELECT')
                   ELSE false END)
          AND NOT (CASE WHEN to_regclass('control.forward_stream') IS NOT NULL
                   THEN has_table_privilege(current_user,to_regclass('control.forward_stream'),'SELECT')
                   ELSE false END)",
    )
    .bind(permit.wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| CoreError::Forbidden)?;
    if !base_ok {
        return Err(CoreError::Forbidden);
    }
    sqlx::query("SELECT set_config('app.wid',$1,true)")
        .bind(permit.wid.to_string())
        .execute(&mut *tx)
        .await
        .map_err(|_| CoreError::Internal)?;
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.sync_head WHERE wid=$1)
          AND (SELECT count(*) FROM app.users WHERE wid=$1)=1
          AND EXISTS(SELECT FROM app.users WHERE wid=$1 AND id='local-owner' AND status='active')
          AND EXISTS(SELECT FROM app.memberships WHERE wid=$1 AND workspace_id='personal' AND user_id='local-owner' AND status='active')
          AND NOT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$1)
          AND NOT EXISTS(SELECT FROM app.stock_finance_bindings WHERE wid=$1)",
    )
    .bind(permit.wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| CoreError::Forbidden)?;
    if !ok {
        return Err(CoreError::Forbidden);
    }
    tx.rollback().await.map_err(|_| CoreError::Internal)
}

pub async fn connect(variable: &'static str, permit: Permit, process: Process) -> Result<PgStore> {
    let mode = core_domain::site::account::route_mode()?;
    let raw = Zeroizing::new(std::env::var(variable).map_err(|_| CoreError::Invalid)?);
    connect_scoped(raw, permit, process, mode).await
}

pub(super) async fn connect_unified_workspace(
    raw: Zeroizing<String>,
    permit: Permit,
    workspace_key: &str,
) -> Result<PgStore> {
    let pg_env = std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    });
    validate_forward_url(&raw, pg_env, permit.cut_id, Process::Workspace)?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&raw)
        .await
        .map_err(|_| CoreError::Busy)?;
    check_forward_role(&pool, &permit, Process::Workspace, workspace_key).await?;
    pool.close().await;
    PgStore::connect(&raw, pool_size(Process::Workspace, None), permit).await
}

pub(super) async fn connect_scoped(
    raw: Zeroizing<String>,
    permit: Permit,
    process: Process,
    mode: core_domain::site::account::RouteMode,
) -> Result<PgStore> {
    use core_domain::site::account::RouteMode;
    let pg_env = std::env::vars_os().any(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PG")
    });
    match &mode {
        RouteMode::ForwardMigrated(workspace_key) => {
            validate_forward_env(cfg!(feature = "account-canary"), workspace_key, |name| {
                std::env::var(name).ok()
            })?;
            validate_forward_url(&raw, pg_env, permit.cut_id, process)?;
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(2))
                .connect(&raw)
                .await
                .map_err(|_| CoreError::Busy)?;
            check_forward_role(&pool, &permit, process, workspace_key).await?;
            pool.close().await;
            PgStore::connect(&raw, pool_size(process, None), permit).await
        }
        RouteMode::SignupSlot(slot) => {
            if !cfg!(feature = "account-canary") {
                return Err(CoreError::Forbidden);
            }
            validate_signup_env(process, slot, |name| std::env::var(name).ok())?;
            validate_url(&raw, pg_env)?;
            validate_canary_url(&raw, process, Some(slot.as_str()))?;
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(2))
                .connect(&raw)
                .await
                .map_err(|_| CoreError::Busy)?;
            check_role(&pool, permit.wid, process, Some(slot.as_str())).await?;
            pool.close().await;
            PgStore::connect(&raw, pool_size(process, Some(slot.as_str())), permit).await
        }
        RouteMode::Canary | RouteMode::Plain => {
            validate_url(&raw, pg_env)?;
            if cfg!(feature = "account-canary") {
                validate_canary_url(&raw, process, None)?;
            }
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .acquire_timeout(Duration::from_secs(2))
                .connect(&raw)
                .await
                .map_err(|_| CoreError::Busy)?;
            check_role(&pool, permit.wid, process, None).await?;
            pool.close().await;
            PgStore::connect(&raw, pool_size(process, None), permit).await
        }
    }
}

pub(super) fn open_private(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let f = options.open(path).map_err(|_| CoreError::Invalid)?;
    let meta = f.metadata().map_err(|_| CoreError::Invalid)?;
    if !meta.is_file() || meta.is_symlink() {
        return Err(CoreError::Invalid);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(CoreError::Invalid);
        }
    }
    Ok(f)
}

/// Open once and check the exact file descriptor supplying both uses.
pub fn key(path: &Path) -> Result<(Key, Zeroizing<[u8; 32]>)> {
    let mut f = open_private(path)?;
    if f.metadata().map_err(|_| CoreError::Invalid)?.len() != 32 {
        return Err(CoreError::Invalid);
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    f.read_exact(&mut *bytes).map_err(|_| CoreError::Invalid)?;
    Ok((Key::new(&*bytes)?, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_test_inputs() {
        assert!(origin("http://127.0.0.1:8800") && origin("https://[::1]"));
        for s in [
            "http://localhost",
            "https://example.org",
            "http://127.0.0.1:0",
            "http://127.0.0.1/path",
            "http://x@127.0.0.1",
        ] {
            assert!(!origin(s), "{s}");
        }
        for s in [
            "postgres://127.0.0.1/test_core",
            "postgresql://[::1]:5432/core_test",
        ] {
            assert!(validate_url(s, false).is_ok());
            assert!(validate_url(s, true).is_err());
        }
        for s in [
            "127.0.0.1/latest",
            "127.0.0.1/contest",
            "127.0.0.1/attest",
            "localhost/test_core",
            "127.0.0.1/test_core#fragment",
            "127.0.0.1/test_core?host=remote",
            "[::1]:0/core_test",
            "192.0.2.1/test_core",
            "127.0.0.1/test_core%2fother",
            "127.0.0.1/test_core/more",
        ] {
            assert!(
                validate_url(&format!("postgres://{s}"), false).is_err(),
                "{s}"
            );
        }
    }

    #[test]
    fn start_rejects_external_addresses_and_unsafe_overrides() {
        // A child process avoids modifying global environment in async tests.
        const MODE: &str = "CORE_TEST_ADMISSION_CASE";
        if let Ok(mode) = std::env::var(MODE) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let err = rt.block_on(super::super::start()).unwrap_err();
            assert_eq!(
                err.to_string(),
                "invalid workspace startup configuration",
                "{mode}"
            );
            return;
        }
        let config = std::env::temp_dir().join(format!("workspace-{}.json", Uuid::new_v4()));
        let settings = serde_json::json!({
            "wid":Uuid::new_v4(),"cut_id":Uuid::new_v4(),"cut_epoch":1,
            "core_id":"public","workspace_core_id":"personal","origin":"http://127.0.0.1:8800",
            "incoming":"missing","outgoing":"missing","bridge":"missing","workspace_key":"missing","protection":"missing",
            "edge_internal":"127.0.0.1:8802"
        });
        std::fs::write(&config, settings.to_string()).unwrap();
        for addr in ["0.0.0.0:8888", "127.0.0.1:0", "127.0.0.1:8802"] {
            let result=std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact","compose::admission::tests::start_rejects_external_addresses_and_unsafe_overrides"])
                .env(MODE,addr).env("CORE_SERVICE_CONFIG",&config)
                .env("CORE_SERVICE_ADDR",addr).env_remove("CORE_SERVICE_TEST_DATABASE_URL")
                .output().unwrap();
            assert!(result.status.success());
        }
        std::fs::remove_file(config).unwrap();
    }

    #[tokio::test]
    async fn swapped_roles_leave_leases_and_delivery_state_untouched() {
        use core_store::postgres::fixture::isolated;
        isolated(|db| async move {
            let store=db.store().await;
            let (ctx,_) = core_store::test_support::workspace(db.wid,1);
            let f=ctx.claim(&store,&core_store::postgres::fixture::call()).await.unwrap();
            db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
              INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,claim_until,attempts)
              VALUES(app.current_wid(),'fixture','probe','local','sending',now(),1,gen_random_uuid(),now(),1)").await;
            db.phase("RUST_ACTIVE").await;
            let before=||sqlx::query_scalar::<_,serde_json::Value>(
                "SELECT jsonb_build_array((SELECT jsonb_agg(a ORDER BY a.wid) FROM control.authority a),
                    (SELECT jsonb_agg(h) FROM app.sync_head h), (SELECT jsonb_agg(o) FROM app.outbox o))"
            ).fetch_one(&db.admin);
            let saved=before().await.unwrap();
            let edge=Process::Edge(SocketAddr::from(([127,0,0,1],8810)));
            for (pool,role) in [(&db.runtime,edge),(&db.edge,Process::Workspace),(&db.shadow,Process::Workspace)] {
                assert!(matches!(check_role(pool,db.wid,role,None).await,Err(CoreError::Forbidden)));
            }
            assert!(check_role(&db.edge,db.wid,edge,None).await.is_err());
            check_role(&db.runtime,db.wid,Process::Workspace,None).await.unwrap();
            assert_eq!(before().await.unwrap(),saved);
        }).await;
    }

    #[test]
    fn signup_slot_ports_urls_pools_and_env_are_strictly_bounded() {
        assert_eq!(valid_signup_slot("0001"), Some(1));
        assert_eq!(valid_signup_slot("0999"), Some(999));
        for bad in [
            "", "0", "0000", "1000", "001", "00010", "00a1", "-001", "../1",
        ] {
            assert_eq!(valid_signup_slot(bad), None, "{bad}");
            assert!(signup_ports(bad).is_err(), "{bad}");
        }

        let p1 = signup_ports("0001").unwrap();
        assert_eq!(p1.edge_public, SocketAddr::from(([127, 0, 0, 1], 20006)));
        assert_eq!(p1.workspace, SocketAddr::from(([127, 0, 0, 1], 20007)));
        assert_eq!(p1.edge_internal, SocketAddr::from(([127, 0, 0, 1], 20008)));
        assert_eq!(p1.node, SocketAddr::from(([127, 0, 0, 1], 20009)));
        assert_eq!(p1.issuer, SocketAddr::from(([127, 0, 0, 1], 20010)));

        let p999 = signup_ports("0999").unwrap();
        assert_eq!(p999.edge_public, SocketAddr::from(([127, 0, 0, 1], 24996)));
        assert_eq!(p999.issuer, SocketAddr::from(([127, 0, 0, 1], 25000)));

        assert_eq!(pool_size(Process::Edge(p1.issuer), None), 6);
        assert_eq!(pool_size(Process::Workspace, None), 8);
        assert_eq!(pool_size(Process::Edge(p1.issuer), Some("0001")), 3);
        assert_eq!(pool_size(Process::Workspace, Some("0001")), 4);

        let db = "test_canary_0123456789abcdef0123456789abcdef";
        let edge_url = format!("postgres://{db}_s0001_edge:pw@127.0.0.1:56434/{db}");
        let work_url = format!("postgres://{db}_s0001_second:pw@127.0.0.1:56434/{db}");
        assert!(validate_canary_url(&edge_url, Process::Edge(p1.issuer), Some("0001")).is_ok());
        assert!(validate_canary_url(&work_url, Process::Workspace, Some("0001")).is_ok());
        // Cross-slot, swapped role, single-account role, empty password, wrong host/port/db are rejected.
        assert!(validate_canary_url(&edge_url, Process::Edge(p1.issuer), Some("0002")).is_err());
        assert!(validate_canary_url(&edge_url, Process::Workspace, Some("0001")).is_err());
        assert!(validate_canary_url(&work_url, Process::Edge(p1.issuer), Some("0001")).is_err());
        assert!(
            validate_canary_url(
                &format!("postgres://{db}_edge:pw@127.0.0.1:56434/{db}"),
                Process::Edge(p1.issuer),
                Some("0001"),
            )
            .is_err()
        );
        assert!(
            validate_canary_url(
                &format!("postgres://{db}_s0001_edge@127.0.0.1:56434/{db}"),
                Process::Edge(p1.issuer),
                Some("0001"),
            )
            .is_err()
        );
        assert!(
            validate_canary_url(
                &format!("postgres://{db}_s0001_second:pw@[::1]:56434/{db}"),
                Process::Workspace,
                Some("0001"),
            )
            .is_err()
        );
        // Single-account mode stays unchanged.
        assert!(
            validate_canary_url(
                &format!("postgres://{db}_edge:pw@127.0.0.1:56434/{db}"),
                Process::Edge(SocketAddr::from(([127, 0, 0, 1], 18905))),
                None,
            )
            .is_ok()
        );

        let email_hash = "a".repeat(64);
        assert!(
            validate_signup_env(Process::Edge(p1.issuer), "0001", |k| {
                (k == "CORE_CANARY_EMAIL_SHA256").then(|| email_hash.clone())
            })
            .is_ok()
        );
        assert!(
            validate_signup_env(Process::Edge(p1.issuer), "0001", |k| match k {
                "CORE_CANARY_EMAIL_SHA256" => Some(email_hash.clone()),
                "CORE_CANARY_WORKSPACE_KEY" => Some("b".repeat(64)),
                _ => None,
            })
            .is_err()
        );
        assert!(validate_signup_env(Process::Edge(p1.issuer), "0001", |_| None).is_err());
        assert!(
            validate_signup_env(
                Process::Edge(SocketAddr::from(([127, 0, 0, 1], 18905))),
                "0001",
                |k| (k == "CORE_CANARY_EMAIL_SHA256").then(|| email_hash.clone()),
            )
            .is_err()
        );
        assert!(validate_signup_env(Process::Workspace, "0001", |_| None).is_ok());
        for forbidden in [
            "CORE_CANARY_WORKSPACE_KEY",
            "CORE_CANARY_EMAIL_SHA256",
            "CORE_CANARY_APNS_SINGLE_OWNER",
            "NEXBOT_APNS_KEY_FILE",
        ] {
            assert!(
                validate_signup_env(Process::Workspace, "0001", |k| {
                    (k == forbidden).then(|| "1".into())
                })
                .is_err(),
                "{forbidden}"
            );
        }
    }

    #[test]
    fn signup_workspace_gate_enforces_slot_paths_ports_and_isolation() {
        let base = std::env::temp_dir().join(format!("r447-host-{}", Uuid::new_v4()));
        let signup = base.join("signup");
        let slot_dir = signup.join("0001");
        let state_dir = slot_dir.join("state");
        let run_dir = slot_dir.join("run");
        let protection = run_dir.join("protection");
        let other_state = signup.join("0002").join("state");
        for dir in [
            &base,
            &signup,
            &slot_dir,
            &state_dir,
            &run_dir,
            &protection,
            &other_state,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let config_path = state_dir.join("workspace.json");
        std::fs::write(&config_path, b"{}").unwrap();
        for name in ["g_to_w", "w_to_g", "bridge", "workspace_key"] {
            std::fs::write(state_dir.join(name), [7u8; 32]).unwrap();
        }
        std::fs::write(other_state.join("workspace_key"), [9u8; 32]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [
                &signup,
                &slot_dir,
                &state_dir,
                &run_dir,
                &protection,
                &other_state,
            ] {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            for name in ["g_to_w", "w_to_g", "bridge", "workspace_key"] {
                std::fs::set_permissions(
                    state_dir.join(name),
                    std::fs::Permissions::from_mode(0o600),
                )
                .unwrap();
            }
        }

        let ports = signup_ports("0001").unwrap();
        let wid = Uuid::new_v4();
        let cut_id = Uuid::new_v4();
        let ws_core = Uuid::new_v4().to_string();
        let incoming = state_dir.join("g_to_w");
        let outgoing = state_dir.join("w_to_g");
        let bridge = state_dir.join("bridge");
        let workspace_key = state_dir.join("workspace_key");

        let other_key = other_state.join("workspace_key");
        let mk = |key_path, addr: SocketAddr, cut_epoch: u64, shared_feishu: bool| {
            SignupWorkspaceConfig {
                config_path: &config_path,
                addr,
                edge_internal: ports.edge_internal,
                #[cfg(unix)]
                edge_internal_socket: None,
                wid,
                cut_id,
                cut_epoch,
                core_id: "public-site-core",
                workspace_core_id: &ws_core,
                origin: "https://bot.nexorai.com.cn",
                incoming: &incoming,
                outgoing: &outgoing,
                bridge: &bridge,
                workspace_key: key_path,
                protection: &protection,
                has_shared_feishu: shared_feishu,
            }
        };

        assert!(
            validate_signup_workspace_inner(
                true,
                "0001",
                &mk(&workspace_key, ports.workspace, 1, false),
                |_| None,
            )
            .is_ok()
        );
        // Non-canary build rejects signup slot.
        assert!(
            validate_signup_workspace_inner(
                false,
                "0001",
                &mk(&workspace_key, ports.workspace, 1, false),
                |_| None,
            )
            .is_err()
        );
        // Cross-slot key file is rejected.
        assert!(
            validate_signup_workspace_inner(
                true,
                "0001",
                &mk(&other_key, ports.workspace, 1, false),
                |_| None,
            )
            .is_err()
        );
        // Wrong slot port, wrong cut_epoch, and shared_feishu are rejected.
        assert!(
            validate_signup_workspace_inner(
                true,
                "0001",
                &mk(
                    &workspace_key,
                    SocketAddr::from(([127, 0, 0, 1], 18902)),
                    1,
                    false
                ),
                |_| None,
            )
            .is_err()
        );
        assert!(
            validate_signup_workspace_inner(
                true,
                "0001",
                &mk(&workspace_key, ports.workspace, 2, false),
                |_| None,
            )
            .is_err()
        );
        assert!(
            validate_signup_workspace_inner(
                true,
                "0001",
                &mk(&workspace_key, ports.workspace, 1, true),
                |_| None,
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn forward_admission_enforces_ports_database_and_mutual_exclusion() {
        let wk = "a".repeat(64);
        let cut_id = Uuid::new_v4();
        let other_cut = Uuid::new_v4();
        let wid = Uuid::new_v4();
        let issuer = SocketAddr::from(([127, 0, 0, 1], 26005));

        // Forward URL requires exact `nexbot_<cut_id.simple()>` DB, loopback, non-shadow/canary/admin user.
        let good_edge_url = format!(
            "postgres://nex_edge:secret@127.0.0.1:56435/nexbot_{}",
            cut_id.simple()
        );
        let good_work_url = format!(
            "postgres://nex_workspace:secret@127.0.0.1:56435/nexbot_{}",
            cut_id.simple()
        );
        assert!(validate_forward_url(&good_edge_url, false, cut_id, Process::Edge(issuer)).is_ok());
        assert!(validate_forward_url(&good_work_url, false, cut_id, Process::Workspace).is_ok());
        assert!(validate_forward_url(&good_edge_url, true, cut_id, Process::Edge(issuer)).is_err());
        assert!(
            validate_forward_url(&good_edge_url, false, other_cut, Process::Edge(issuer)).is_err()
        );
        assert!(validate_forward_url(&good_edge_url, false, cut_id, Process::Workspace).is_err());
        assert!(
            validate_forward_url(&good_work_url, false, cut_id, Process::Edge(issuer)).is_err()
        );
        for bad_url in [
            format!(
                "postgres://nex_edge:secret@127.0.0.1:56435/nex_forward_{}",
                cut_id.simple()
            ),
            format!(
                "postgres://nex_edge:secret@127.0.0.1:56435/test_canary_{}",
                cut_id.simple()
            ),
            format!(
                "postgres://postgres:secret@127.0.0.1:56435/nexbot_{}",
                cut_id.simple()
            ),
            format!(
                "postgres://nex_edge@127.0.0.1:56435/nexbot_{}",
                cut_id.simple()
            ),
            format!(
                "postgres://nex_edge:secret@example.com:56435/nexbot_{}",
                cut_id.simple()
            ),
        ] {
            assert!(
                validate_forward_url(&bad_url, false, cut_id, Process::Edge(issuer)).is_err(),
                "{bad_url}"
            );
        }

        // Edge ports: public MUST be in 25101..=25999; peers must not collide with reserved or signup ranges.
        let p = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
        assert!(
            validate_forward_edge_ports(p(25101), p(26002), p(26003), p(26004), p(26005)).is_ok()
        );
        assert!(
            validate_forward_edge_ports(p(25999), p(26002), p(26003), p(26004), p(26005)).is_ok()
        );
        for bad_pub in [8799, 18901, 18907, 20006, 25000, 25100, 26000] {
            assert!(
                validate_forward_edge_ports(p(bad_pub), p(26002), p(26003), p(26004), p(26005))
                    .is_err(),
                "public port {bad_pub}"
            );
        }
        for bad_peer in [8799, 18901, 18907, 20006, 24996, 25102, 56434] {
            assert!(
                validate_forward_edge_ports(p(25101), p(bad_peer), p(26003), p(26004), p(26005))
                    .is_err(),
                "peer port {bad_peer}"
            );
        }

        // Workspace config validation & env mutual exclusion.
        let cfg = |addr: u16, edge_int: u16, shared_feishu: bool| ForwardWorkspaceConfig {
            addr: p(addr),
            edge_internal: p(edge_int),
            wid,
            cut_id,
            cut_epoch: 1,
            core_id: "public-migrated-core",
            workspace_core_id: "ws-migrated-core",
            origin: "https://bot.nexorai.com.cn",
            has_shared_feishu: shared_feishu,
        };
        assert!(
            validate_forward_workspace_inner(true, &wk, &cfg(26003, 26002, false), |_| None)
                .is_ok()
        );
        assert!(
            validate_forward_workspace_inner(false, &wk, &cfg(26003, 26002, false), |_| None)
                .is_err()
        );
        assert!(
            validate_forward_workspace_inner(true, &wk, &cfg(26003, 26002, true), |_| None)
                .is_err()
        );
        assert!(
            validate_forward_workspace_inner(true, &wk, &cfg(25101, 26002, false), |_| None)
                .is_err()
        );
        assert!(
            validate_forward_workspace_inner(true, &wk, &cfg(20007, 26002, false), |_| None)
                .is_err()
        );
        for mixed in [
            "CORE_CANARY_SLOT",
            "CORE_CANARY_EMAIL_SHA256",
            "CORE_CANARY_WORKSPACE_KEY",
        ] {
            assert!(
                validate_forward_workspace_inner(true, &wk, &cfg(26003, 26002, false), |k| {
                    (k == mixed).then(|| "x".into())
                })
                .is_err(),
                "mixed {mixed}"
            );
        }
    }
}
