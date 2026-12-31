//! Single shared module for resolving, splitting, and verifying the legacy Core's
//! effective runtime environment (LaunchAgent plist -> strict 7-line run-core.py
//! -> config/runtime-env.json -> role env files + pinned SHA-256 digests).
//! Never echoes env values or unvalidated key names in errors or reports.
use crate::switch::{Failure, mode};
use ring::digest;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, OpenOptions},
    io::Read,
    path::{Component, Path, PathBuf},
};
use zeroize::Zeroizing;

const SHARED_APP_KEY: &str = "NEX_CORE_STOCK_FEISHU_APP_ID";
const PUBLIC_ORIGIN_KEY: &str = "NEX_CORE_PUBLIC_ORIGIN";
const GOOGLE_CREDS_KEY: &str = "GOOGLE_APPLICATION_CREDENTIALS";
const PATH_KEY: &str = "PATH";
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_ENV_KEY_LEN: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Edge,
    Workspace,
    Legacy,
}

impl Role {
    fn tag(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Workspace => "workspace",
            Self::Legacy => "legacy",
        }
    }
    fn bit(self) -> u8 {
        match self {
            Self::Edge => 1,
            Self::Workspace => 2,
            Self::Legacy => 4,
        }
    }
}

#[derive(Clone, Copy)]
struct RoleMask(u8);

impl RoleMask {
    const NONE: Self = Self(0);
    const EDGE: Self = Self(1);
    const WORK_LEGACY: Self = Self(2 | 4);
    const LEGACY: Self = Self(4);
    const ALL: Self = Self(1 | 2 | 4);
    fn includes(self, role: Role) -> bool {
        self.0 & role.bit() != 0
    }
}

/// Private file-path keys not present in production today. If any appears,
/// fail closed immediately instead of copying or exposing a private key path.
const UNSUPPORTED_PRIVATE_FILE_KEYS: &[&str] = &[
    "NEXBOT_APNS_KEY_FILE",
    "NEX_TOKENDANCE_INTERNAL_SECRET_FILE",
    "TOKENDANCE_NEX_INTERNAL_SECRET_FILE",
];

/// Single audited allowlist of runtime environment keys and their target roles.
const ALLOWLIST: &[(&str, RoleMask)] = &[
    // Proxy / runtime basics
    ("HTTP_PROXY", RoleMask::ALL),
    ("HTTPS_PROXY", RoleMask::ALL),
    ("NO_PROXY", RoleMask::ALL),
    ("http_proxy", RoleMask::ALL),
    ("https_proxy", RoleMask::ALL),
    ("no_proxy", RoleMask::ALL),
    ("grpc_proxy", RoleMask::WORK_LEGACY),
    ("GRPC_PROXY", RoleMask::WORK_LEGACY),
    ("no_grpc_proxy", RoleMask::WORK_LEGACY),
    ("NO_GRPC_PROXY", RoleMask::WORK_LEGACY),
    ("NODE_USE_ENV_PROXY", RoleMask::WORK_LEGACY),
    ("TZ", RoleMask::ALL),
    ("PATH", RoleMask::LEGACY),
    // Dictation / Google Cloud STT / Doubao ASR
    (GOOGLE_CREDS_KEY, RoleMask::WORK_LEGACY),
    ("NEXBOT_DICTATION_PROVIDER", RoleMask::WORK_LEGACY),
    ("NEXBOT_DICTATION_HOTWORDS", RoleMask::WORK_LEGACY),
    ("NEXBOT_GOOGLE_STT_PROJECT_ID", RoleMask::WORK_LEGACY),
    ("GOOGLE_CLOUD_PROJECT", RoleMask::WORK_LEGACY),
    ("NEXBOT_GOOGLE_STT_LOCATION", RoleMask::WORK_LEGACY),
    ("NEXBOT_GOOGLE_STT_MODEL", RoleMask::WORK_LEGACY),
    ("NEXBOT_GOOGLE_STT_LANGUAGE", RoleMask::WORK_LEGACY),
    ("NEXBOT_DOUBAO_ASR_API_KEY", RoleMask::WORK_LEGACY),
    ("NEXBOT_DOUBAO_ASR_RESOURCE_ID", RoleMask::WORK_LEGACY),
    // Models / private hosts / catalog
    ("NEX_ALLOWED_PRIVATE_MODEL_HOSTS", RoleMask::WORK_LEGACY),
    ("OMB_DISABLE_MODEL_CATALOG_FETCH", RoleMask::WORK_LEGACY),
    // Attachment / release OSS
    ("NEX_ATTACHMENT_STORAGE", RoleMask::ALL),
    ("OSS_ACCESS_KEY_ID", RoleMask::ALL),
    ("OSS_ACCESS_KEY_SECRET", RoleMask::ALL),
    ("OSS_BUCKET", RoleMask::ALL),
    ("OSS_ENDPOINT", RoleMask::ALL),
    // Core network / identity
    ("NEX_CORE_DATA_DIR", RoleMask::NONE),
    ("NEX_CORE_HOST", RoleMask::NONE),
    ("NEX_CORE_PORT", RoleMask::NONE),
    (PUBLIC_ORIGIN_KEY, RoleMask::NONE),
    ("NEX_CORE_TRUST_PROXY", RoleMask::EDGE),
    ("NEX_CORE_TRUST_PROXY_HEADER", RoleMask::EDGE),
    ("NEX_CORE_USER_SERVICE_SECRET", RoleMask::EDGE),
    ("NEXBOT_ENABLE_PHONE_LOGIN", RoleMask::EDGE),
    // Preserve Node's existing role environment. Rust only needs the old
    // app ID in the frozen import split, never in either process environment.
    ("NEX_CORE_STOCK_URL", RoleMask::LEGACY),
    ("NEX_CORE_STOCK_TOKEN", RoleMask::LEGACY),
    ("NEX_CORE_STOCK_INSTANCE", RoleMask::LEGACY),
    ("NEX_CORE_STOCK_CORE_ID", RoleMask::LEGACY),
    (SHARED_APP_KEY, RoleMask::NONE),
    // APNs non-file settings (NEXBOT_APNS_KEY_FILE is rejected explicitly)
    ("NEXBOT_APNS_TOPIC", RoleMask::WORK_LEGACY),
    ("NEXBOT_APNS_KEY_ID", RoleMask::WORK_LEGACY),
    ("NEXBOT_APNS_TEAM_ID", RoleMask::WORK_LEGACY),
    // Memory retrieval defaults
    ("NEX_EMBEDDINGS_BASE_URL", RoleMask::WORK_LEGACY),
    ("NEX_EMBEDDINGS_DIMENSIONS", RoleMask::WORK_LEGACY),
    ("NEX_EMBEDDINGS_MODEL", RoleMask::WORK_LEGACY),
    ("NEX_EMBEDDINGS_API_KEY", RoleMask::WORK_LEGACY),
    ("NEX_RERANK_BASE_URL", RoleMask::WORK_LEGACY),
    ("NEX_RERANK_FORMAT", RoleMask::WORK_LEGACY),
    ("NEX_RERANK_MODEL", RoleMask::WORK_LEGACY),
    ("NEX_RERANK_API_KEY", RoleMask::WORK_LEGACY),
    // Connectors OAuth
    ("NEX_GOOGLE_CLIENT_ID", RoleMask::WORK_LEGACY),
    ("NEX_GOOGLE_CLIENT_SECRET", RoleMask::WORK_LEGACY),
    ("NEX_GOOGLE_REDIRECT_URI", RoleMask::WORK_LEGACY),
    ("NEX_GITHUB_CLIENT_ID", RoleMask::WORK_LEGACY),
    ("NEX_GITHUB_CLIENT_SECRET", RoleMask::WORK_LEGACY),
    // TokenDance CLI stats (INTERNAL_SECRET_FILE keys are rejected explicitly)
    ("NEX_TOKENDANCE_API_BASE_URL", RoleMask::WORK_LEGACY),
    ("TOKENDANCE_API_BASE_URL", RoleMask::WORK_LEGACY),
    ("NEX_TOKENDANCE_CONNECT_HOST", RoleMask::WORK_LEGACY),
    ("TOKENDANCE_CONNECT_HOST", RoleMask::WORK_LEGACY),
    ("NEX_TOKENDANCE_PUBLIC_BASE_URL", RoleMask::WORK_LEGACY),
    ("TOKENDANCE_PUBLIC_BASE_URL", RoleMask::WORK_LEGACY),
    ("NEX_TOKENDANCE_INTERNAL_SECRET", RoleMask::WORK_LEGACY),
    ("TOKENDANCE_NEX_INTERNAL_SECRET", RoleMask::WORK_LEGACY),
    // Jev decision / CLI translation / optional native group routing
    ("NEX_GROUP_WORK_JEV_CORE_ID", RoleMask::WORK_LEGACY),
    ("NEX_TRANSLATION_JEV_CORE_ID", RoleMask::WORK_LEGACY),
    ("NEX_TRANSLATION_JEV_PROXY", RoleMask::WORK_LEGACY),
    ("NEX_JEV_ALLOWED_CORE_IDS", RoleMask::WORK_LEGACY),
    ("OMB_JEV_API_KEY", RoleMask::WORK_LEGACY),
    ("TYPESAFE_API_KEY", RoleMask::WORK_LEGACY),
    ("TYPESAFE_JEV_BASE_URL", RoleMask::WORK_LEGACY),
    ("TYPESAFE_JEV_PROXY", RoleMask::WORK_LEGACY),
    ("NEX_CLI_AUTO_TRANSLATION", RoleMask::WORK_LEGACY),
];

fn allowlist_mask(key: &str) -> Option<RoleMask> {
    ALLOWLIST.iter().find_map(|&(k, m)| (k == key).then_some(m))
}

fn unsupported_private_file_key(key: &str) -> Option<&'static str> {
    UNSUPPORTED_PRIVATE_FILE_KEYS
        .iter()
        .copied()
        .find(|&k| k == key)
}

fn is_os_launcher_key(key: &str) -> bool {
    matches!(
        key,
        "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "TMPDIR"
            | "LANG"
            | "LC_ALL"
            | "LC_CTYPE"
            | "PYTHONUNBUFFERED"
            | "PYTHONDONTWRITEBYTECODE"
    )
}

pub(crate) fn valid_https_origin(origin: &str) -> bool {
    origin.strip_prefix("https://").is_some_and(|v| {
        !v.is_empty()
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:".contains(&b))
    })
}

pub(crate) fn valid_env_key(key: &str) -> bool {
    let b = key.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_ENV_KEY_LEN
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn forbidden_env_key(role: Role, key: &str) -> bool {
    key.starts_with("CORE_")
        || key.starts_with("PG")
        || key.starts_with("DYLD_")
        || key.starts_with("LD_")
        || matches!(
            key,
            "IFS"
                | "ENV"
                | "BASH_ENV"
                | "NODE_OPTIONS"
                | "NODE_EXTRA_CA_CERTS"
                | "HOME"
                | "USER"
                | "LOGNAME"
                | "SHELL"
        )
        || (key == PATH_KEY && role != Role::Legacy)
}

pub(crate) fn sha(data: &[u8]) -> String {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn system_uid(name: &str) -> Option<u32> {
    #[cfg(unix)]
    {
        nix::unistd::User::from_name(name)
            .ok()
            .flatten()
            .map(|u| u.uid.as_raw())
    }
    #[cfg(not(unix))]
    {
        let _ = name;
        None
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Owners {
    pub(crate) root: Option<u32>,
    pub(crate) edge: Option<u32>,
    pub(crate) work: Option<u32>,
    pub(crate) legacy: u32,
}

impl Owners {
    pub(crate) fn system(legacy: u32) -> Self {
        Self {
            root: Some(0),
            edge: system_uid("_nex_edge"),
            work: system_uid("_nex_work"),
            legacy,
        }
    }
}

/// Safe error carrying only failure category, safe message, and validated key labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EnvError {
    pub(crate) failure: Failure,
    pub(crate) message: String,
    pub(crate) keys: Vec<String>,
}

impl EnvError {
    fn new(failure: Failure, message: impl Into<String>) -> Self {
        Self {
            failure,
            message: message.into(),
            keys: Vec::new(),
        }
    }
    fn with_keys(failure: Failure, message: impl Into<String>, keys: Vec<String>) -> Self {
        Self {
            failure,
            message: message.into(),
            keys,
        }
    }
}

fn invalid(message: impl Into<String>) -> EnvError {
    EnvError::new(Failure::InvalidConfig, message)
}

fn invalid_key(message: impl Into<String>, label: impl Into<String>) -> EnvError {
    EnvError::with_keys(Failure::InvalidConfig, message, vec![label.into()])
}

impl From<Failure> for EnvError {
    fn from(failure: Failure) -> Self {
        Self::new(failure, "invalid legacy environment")
    }
}

pub(crate) type EnvResult<T> = std::result::Result<T, EnvError>;

pub(crate) struct GoogleCredentials {
    pub(crate) bytes: Zeroizing<Vec<u8>>,
    pub(crate) sha256: String,
}

pub(crate) struct LegacyEnv {
    // The install plan has not published launcher pins yet. Keep the exact
    // target from the same script bytes that produced launcher_sha256.
    pub(crate) launcher_service: Option<PathBuf>,
    pub(crate) shared_feishu_app_id: Option<String>,
    pub(crate) public_origin: Option<String>,
    pub(crate) launcher_sha256: Option<String>,
    pub(crate) runtime_env_sha256: Option<String>,
    pub(crate) google_credentials: Option<GoogleCredentials>,
    pub(crate) edge_env: Zeroizing<Vec<u8>>,
    pub(crate) workspace_env: Zeroizing<Vec<u8>>,
    pub(crate) legacy_env: Zeroizing<Vec<u8>>,
    pub(crate) edge_keys: BTreeMap<String, String>,
    pub(crate) workspace_keys: BTreeMap<String, String>,
    pub(crate) legacy_keys: BTreeMap<String, String>,
}

pub(crate) struct VerifiedLegacy {
    pub(crate) shared_feishu_app_id: Option<String>,
    pub(crate) public_origin: Option<String>,
    pub(crate) google_credentials_sha256: Option<String>,
    pub(crate) edge_env_sha256: String,
    pub(crate) workspace_env_sha256: String,
    pub(crate) legacy_env_sha256: String,
    pub(crate) edge_keys: BTreeMap<String, String>,
    pub(crate) workspace_keys: BTreeMap<String, String>,
    pub(crate) legacy_keys: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Eq)]
enum LaunchTarget {
    DirectNode,
    Launcher(PathBuf),
}

struct ParsedPlist {
    #[cfg(unix)]
    service: Option<PathBuf>,
    target: LaunchTarget,
    env: BTreeMap<String, Zeroizing<String>>,
}

struct ParsedLauncher {
    service: PathBuf,
    env_path: PathBuf,
    path_value: Zeroizing<String>,
}

/// Installer entry point: resolve the legacy environment and produce the three
/// role env files plus optional Google credentials bytes and pinned digests.
pub(crate) fn resolve(
    plist: &[u8],
    label: &str,
    home: Option<&Path>,
    base: &Path,
    is_drill: bool,
    mut read_file: impl FnMut(&Path) -> std::result::Result<Zeroizing<Vec<u8>>, String>,
) -> std::result::Result<LegacyEnv, String> {
    resolve_with_reader(plist, label, home, base, is_drill, |path| {
        read_file(path).map_err(|msg| EnvError::new(Failure::Permission, msg))
    })
    .map_err(|e| e.message)
}

#[cfg(test)]
pub(crate) fn resolve_effective_app_id_with_reader(
    plist: &[u8],
    label: &str,
    home: Option<&Path>,
    is_drill: bool,
    mut read_file: impl FnMut(&Path) -> std::result::Result<Zeroizing<Vec<u8>>, Failure>,
) -> EnvResult<Option<String>> {
    resolve_with_reader(
        plist,
        label,
        home,
        Path::new("/Users/Shared/nexbot-local"),
        is_drill,
        |path| read_file(path).map_err(EnvError::from),
    )
    .map(|resolved| resolved.shared_feishu_app_id)
}

fn resolve_with_reader(
    plist: &[u8],
    label: &str,
    home: Option<&Path>,
    base: &Path,
    is_drill: bool,
    mut read_file: impl FnMut(&Path) -> EnvResult<Zeroizing<Vec<u8>>>,
) -> EnvResult<LegacyEnv> {
    if plist.len() > MAX_INPUT_BYTES {
        return Err(invalid("old Core launch configuration too large"));
    }
    let parsed = parse_launch_plist(plist, label, home)?;
    if is_drill {
        if parsed.target != LaunchTarget::DirectNode || parsed.env.contains_key(SHARED_APP_KEY) {
            return Err(invalid(
                "drill launch configuration must run node directly without shared app",
            ));
        }
        return Ok(LegacyEnv {
            shared_feishu_app_id: None,
            public_origin: None,
            launcher_service: None,
            launcher_sha256: None,
            runtime_env_sha256: None,
            google_credentials: None,
            edge_env: Zeroizing::new(Vec::new()),
            workspace_env: Zeroizing::new(Vec::new()),
            legacy_env: Zeroizing::new(Vec::new()),
            edge_keys: BTreeMap::new(),
            workspace_keys: BTreeMap::new(),
            legacy_keys: BTreeMap::new(),
        });
    }

    let mut effective: BTreeMap<String, Zeroizing<String>> = BTreeMap::new();
    let mut unknown_keys: BTreeSet<String> = BTreeSet::new();
    let mut unsupported_file_keys: BTreeSet<&'static str> = BTreeSet::new();

    merge_entries(
        parsed.env.into_iter(),
        &mut effective,
        &mut unknown_keys,
        &mut unsupported_file_keys,
    )?;

    let (launcher_sha256, runtime_env_sha256, launcher_service) = match parsed.target {
        LaunchTarget::DirectNode => (None, None, None),
        LaunchTarget::Launcher(script_path) => {
            let script_bytes = read_file(&script_path)?;
            if script_bytes.len() > MAX_INPUT_BYTES {
                return Err(invalid("legacy launcher script too large"));
            }
            let launcher_sha256 = sha(&script_bytes);
            let launcher = parse_launcher_script(&script_bytes, &script_path)?;

            let env_bytes = read_file(&launcher.env_path)?;
            if env_bytes.len() > MAX_INPUT_BYTES {
                return Err(invalid("runtime-env.json too large"));
            }
            let runtime_env_sha256 = sha(&env_bytes);
            let json_map = parse_runtime_env_map(&env_bytes)?;
            merge_entries(
                json_map.into_iter(),
                &mut effective,
                &mut unknown_keys,
                &mut unsupported_file_keys,
            )?;

            // Line 5 (`env['PATH']='<PATH>'`) executes after `env.update(...)`.
            effective.insert(PATH_KEY.to_owned(), launcher.path_value);
            (
                Some(launcher_sha256),
                Some(runtime_env_sha256),
                Some(launcher.service),
            )
        }
    };

    if !unsupported_file_keys.is_empty() {
        let names = unsupported_file_keys
            .iter()
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let labels = unsupported_file_keys
            .into_iter()
            .map(|k| format!("unsupported-file-key:{k}"))
            .collect();
        return Err(EnvError::with_keys(
            Failure::InvalidConfig,
            format!("unsupported private file environment keys: {names}"),
            labels,
        ));
    }

    if !unknown_keys.is_empty() {
        // Every key in `unknown_keys` has already passed `valid_env_key`.
        let names = unknown_keys.iter().cloned().collect::<Vec<_>>().join(", ");
        let labels = unknown_keys
            .into_iter()
            .map(|k| format!("unknown:{k}"))
            .collect();
        return Err(EnvError::with_keys(
            Failure::InvalidConfig,
            format!("unrecognized legacy environment keys: {names}"),
            labels,
        ));
    }

    let shared_feishu_app_id = effective
        .get(SHARED_APP_KEY)
        .map(|raw| validate_app_id(raw))
        .transpose()?;

    let public_origin = match effective.get(PUBLIC_ORIGIN_KEY) {
        Some(raw) => Some(validate_origin(raw)?),
        None => None,
    };

    let google_credentials = match effective.get(GOOGLE_CREDS_KEY) {
        Some(raw) => {
            let path = resolve_path(raw.trim(), None, home).map_err(|_| {
                invalid_key(
                    "invalid GOOGLE_APPLICATION_CREDENTIALS path",
                    GOOGLE_CREDS_KEY,
                )
            })?;
            let bytes = read_file(&path).map_err(|e| {
                EnvError::with_keys(e.failure, e.message, vec![GOOGLE_CREDS_KEY.to_owned()])
            })?;
            if bytes.is_empty() || bytes.len() > MAX_INPUT_BYTES {
                return Err(invalid_key(
                    "invalid GOOGLE_APPLICATION_CREDENTIALS file size",
                    GOOGLE_CREDS_KEY,
                ));
            }
            serde_json::from_slice::<IgnoredAny>(&bytes).map_err(|_| {
                invalid_key(
                    "invalid GOOGLE_APPLICATION_CREDENTIALS JSON",
                    GOOGLE_CREDS_KEY,
                )
            })?;
            let sha256 = sha(&bytes);
            Some(GoogleCredentials { bytes, sha256 })
        }
        None => None,
    };

    let (edge_env, edge_keys) = build_role_env(&effective, Role::Edge, base)?;
    let (workspace_env, workspace_keys) = build_role_env(&effective, Role::Workspace, base)?;
    let (legacy_env, legacy_keys) = build_role_env(&effective, Role::Legacy, base)?;

    Ok(LegacyEnv {
        launcher_service,
        shared_feishu_app_id,
        public_origin,
        launcher_sha256,
        runtime_env_sha256,
        google_credentials,
        edge_env,
        workspace_env,
        legacy_env,
        edge_keys,
        workspace_keys,
        legacy_keys,
    })
}

fn merge_entries(
    entries: impl Iterator<Item = (String, Zeroizing<String>)>,
    effective: &mut BTreeMap<String, Zeroizing<String>>,
    unknown_keys: &mut BTreeSet<String>,
    unsupported_file_keys: &mut BTreeSet<&'static str>,
) -> EnvResult<()> {
    for (k, v) in entries {
        if !valid_env_key(&k) {
            return Err(invalid("invalid environment key"));
        }
        if is_os_launcher_key(&k) {
            continue;
        }
        if let Some(known) = unsupported_private_file_key(&k) {
            unsupported_file_keys.insert(known);
            continue;
        }
        if allowlist_mask(&k).is_none() {
            unknown_keys.insert(k);
            continue;
        }
        validate_env_value(&k, &v)?;
        effective.insert(k, v);
    }
    Ok(())
}

type RenderedRoleEnv = (Zeroizing<Vec<u8>>, BTreeMap<String, String>);

fn build_role_env(
    effective: &BTreeMap<String, Zeroizing<String>>,
    role: Role,
    base: &Path,
) -> EnvResult<RenderedRoleEnv> {
    let mut out = Zeroizing::new(Vec::new());
    let mut key_digests = BTreeMap::new();
    for (key, value) in effective {
        let Some(mask) = allowlist_mask(key) else {
            return Err(invalid("unrecognized legacy environment key"));
        };
        if !mask.includes(role) {
            continue;
        }
        if !valid_env_key(key) {
            return Err(invalid("invalid environment key"));
        }
        if forbidden_env_key(role, key) {
            return Err(invalid_key(
                format!("forbidden runtime environment key: {key}"),
                format!("forbidden:{}:{key}", role.tag()),
            ));
        }
        let rewritten: Zeroizing<String> = if key == GOOGLE_CREDS_KEY {
            let target = match role {
                Role::Workspace => base.join("config/workspace-google-credentials.json"),
                Role::Legacy => base.join("legacy/google-credentials.json"),
                Role::Edge => unreachable!("GOOGLE_APPLICATION_CREDENTIALS excluded from edge"),
            };
            let s = target.to_str().ok_or_else(|| {
                invalid_key(
                    "invalid GOOGLE_APPLICATION_CREDENTIALS target path",
                    GOOGLE_CREDS_KEY,
                )
            })?;
            Zeroizing::new(s.to_owned())
        } else if key == PATH_KEY {
            Zeroizing::new(validate_legacy_path(value)?)
        } else {
            value.clone()
        };
        validate_env_value(key, &rewritten)?;
        key_digests.insert(key.clone(), sha(rewritten.as_bytes()));
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        out.extend_from_slice(rewritten.as_bytes());
        out.push(b'\n');
    }
    if out.len() > MAX_INPUT_BYTES {
        return Err(invalid("generated role environment file too large"));
    }
    Ok((out, key_digests))
}

fn validate_env_value(key: &str, value: &str) -> EnvResult<()> {
    if value.contains(char::is_control) {
        return Err(invalid_key(
            format!("invalid control characters in key {key}"),
            format!("invalid:{key}"),
        ));
    }
    Ok(())
}

fn validate_app_id(raw: &str) -> EnvResult<String> {
    let trimmed = raw.trim();
    if raw.contains(char::is_control) || trimmed.is_empty() {
        return Err(invalid_key(
            "invalid NEX_CORE_STOCK_FEISHU_APP_ID",
            SHARED_APP_KEY,
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_origin(raw: &str) -> EnvResult<String> {
    let trimmed = raw.trim();
    if raw.contains(char::is_control) || !valid_https_origin(trimmed) {
        return Err(invalid_key(
            "invalid NEX_CORE_PUBLIC_ORIGIN",
            PUBLIC_ORIGIN_KEY,
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_legacy_path(raw: &str) -> EnvResult<String> {
    if raw.is_empty() || raw.contains(char::is_control) {
        return Err(invalid_key("invalid PATH in legacy environment", PATH_KEY));
    }
    let mut clean = Vec::new();
    for entry in raw.split(':') {
        if entry.is_empty()
            || !entry.starts_with('/')
            || entry.chars().any(char::is_whitespace)
            || Path::new(entry)
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(invalid_key(
                "unsafe PATH entry in legacy environment",
                PATH_KEY,
            ));
        }
        clean.push(entry);
    }
    Ok(clean.join(":"))
}

// ---------------------------------------------------------------------------
// Strict 7-line run-core.py shape matcher (static match only, never executed)
// ---------------------------------------------------------------------------

fn launcher_line_err(line_no: usize) -> EnvError {
    invalid(format!("legacy launcher script mismatch at line {line_no}"))
}

fn parse_launcher_script(bytes: &[u8], script_path: &Path) -> EnvResult<ParsedLauncher> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| invalid("legacy launcher script encoding"))?;
    if text.is_empty() {
        return Err(launcher_line_err(1));
    }
    if let Some(cr_line) = text.split('\n').position(|l| l.contains('\r')) {
        return Err(launcher_line_err(cr_line + 1));
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    let lines: Vec<&str> = body.split('\n').collect();
    let get = |idx: usize| {
        lines
            .get(idx)
            .copied()
            .ok_or_else(|| launcher_line_err(idx + 1))
    };

    // Line 1: import os,json,pathlib
    if get(0)? != "import os,json,pathlib" {
        return Err(launcher_line_err(1));
    }
    // Line 2: root=pathlib.Path('<ROOT>')
    let root_str = get(1)?
        .strip_prefix("root=pathlib.Path('")
        .and_then(|s| s.strip_suffix("')"))
        .ok_or_else(|| launcher_line_err(2))?;
    let root_path = validate_launcher_root(root_str, script_path)?;
    // Line 3: env=os.environ.copy()
    if get(2)? != "env=os.environ.copy()" {
        return Err(launcher_line_err(3));
    }
    // Line 4: env.update(json.loads((root/'config/runtime-env.json').read_text()))
    if get(3)? != "env.update(json.loads((root/'config/runtime-env.json').read_text()))" {
        return Err(launcher_line_err(4));
    }
    // Line 5: env['PATH']='<PATH>'
    let raw_path = get(4)?
        .strip_prefix("env['PATH']='")
        .and_then(|s| s.strip_suffix('\''))
        .ok_or_else(|| launcher_line_err(5))?;
    if raw_path.contains('\'') || raw_path.contains('\\') {
        return Err(launcher_line_err(5));
    }
    let path_value = validate_legacy_path(raw_path).map_err(|_| launcher_line_err(5))?;
    // Line 6: os.chdir(root/'releases/<RELEASE>')
    let rel6 = get(5)?
        .strip_prefix("os.chdir(root/'releases/")
        .and_then(|s| s.strip_suffix("')"))
        .ok_or_else(|| launcher_line_err(6))?;
    if !valid_release_name(rel6) {
        return Err(launcher_line_err(6));
    }
    // Line 7: os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/<RELEASE>/core/service.js'),'start','--account-workspaces'],env)
    let rel7 = get(6)?
        .strip_prefix("os.execve('/usr/local/bin/node',['/usr/local/bin/node',str(root/'releases/")
        .and_then(|s| s.strip_suffix("/core/service.js'),'start','--account-workspaces'],env)"))
        .ok_or_else(|| launcher_line_err(7))?;
    if rel7 != rel6 {
        return Err(launcher_line_err(7));
    }
    if lines.len() > 7 {
        return Err(launcher_line_err(8));
    }

    Ok(ParsedLauncher {
        service: root_path
            .join("releases")
            .join(rel6)
            .join("core/service.js"),
        env_path: root_path.join("config/runtime-env.json"),
        path_value: Zeroizing::new(path_value),
    })
}

fn validate_launcher_root(raw: &str, script_path: &Path) -> EnvResult<PathBuf> {
    if raw.is_empty()
        || raw.contains('\'')
        || raw.contains('\\')
        || raw.contains("//")
        || raw.ends_with('/')
        || raw.contains(char::is_control)
    {
        return Err(launcher_line_err(2));
    }
    #[cfg(unix)]
    if !raw.starts_with('/') {
        return Err(launcher_line_err(2));
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || script_path.parent() != Some(path)
    {
        return Err(launcher_line_err(2));
    }
    Ok(path.to_path_buf())
}

fn valid_release_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

// ---------------------------------------------------------------------------
// Read-only digest & file verification (shared by doctor and StartPublic)
// ---------------------------------------------------------------------------

fn attributes(meta: &fs::Metadata) -> (u32, u32, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.uid(), meta.mode() & 0o7777, meta.nlink())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0, 0)
    }
}

pub(crate) fn private(path: &Path, dir: bool, owner: Option<u32>) -> bool {
    unlinked(path)
        && path.symlink_metadata().is_ok_and(|m| {
            let (uid, mode, nlink) = attributes(&m);
            let kind_ok = if dir {
                m.is_dir()
            } else {
                m.is_file() && nlink == 1
            };
            kind_ok && Some(uid) == owner && mode == if dir { 0o700 } else { 0o600 }
        })
}

pub(crate) fn private_mode(path: &Path, owner: Option<u32>, allowed_modes: &[u32]) -> bool {
    unlinked(path)
        && path.symlink_metadata().is_ok_and(|m| {
            let (uid, mode, nlink) = attributes(&m);
            m.is_file()
                && nlink == 1
                && Some(uid) == owner
                && mode & 0o077 == 0
                && allowed_modes.contains(&mode)
        })
}

fn unlinked(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
        && path
            .ancestors()
            .all(|p| p.symlink_metadata().is_ok_and(|m| !m.is_symlink()))
}

pub(crate) fn legacy_mode(owner: u32, mode: u32, links: u64, expected: u32) -> bool {
    owner == expected && mode & 0o400 != 0 && mode & 0o022 == 0 && links == 1
}

pub(crate) fn legacy_file(path: &Path, owner: u32) -> bool {
    unlinked(path)
        && path.symlink_metadata().is_ok_and(|m| {
            let (uid, mode, nlink) = attributes(&m);
            m.is_file() && legacy_mode(uid, mode, nlink, owner)
        })
}

fn read_bounded(path: &Path) -> std::result::Result<Zeroizing<Vec<u8>>, Failure> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = opts.open(path).map_err(|_| Failure::Permission)?;
    let mut data = Zeroizing::new(Vec::new());
    f.take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| Failure::Permission)?;
    if data.len() > MAX_INPUT_BYTES {
        return Err(Failure::InvalidConfig);
    }
    Ok(data)
}

fn verify_pinned_digest(
    path: &Path,
    expected_hex: &str,
    owner: Option<u32>,
) -> std::result::Result<(), Failure> {
    if !private(path, false, owner) {
        return Err(Failure::Permission);
    }
    let stored = read_bounded(path)?;
    if stored.as_slice() != expected_hex.as_bytes() {
        return Err(Failure::Stale);
    }
    Ok(())
}

fn ensure_absent(path: &Path) -> std::result::Result<(), Failure> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(Failure::Stale),
    }
}

fn home_for_legacy(plist: &Path, data: &Path, legacy_uid: u32) -> Option<PathBuf> {
    if let Some(agents) = plist.parent()
        && agents.file_name().and_then(|s| s.to_str()) == Some("LaunchAgents")
        && let Some(lib) = agents.parent()
        && lib.file_name().and_then(|s| s.to_str()) == Some("Library")
        && let Some(home) = lib.parent()
    {
        return Some(home.to_path_buf());
    }
    if data.file_name().and_then(|s| s.to_str()) == Some("data")
        && let Some(nexbot) = data.parent()
        && nexbot.file_name().and_then(|s| s.to_str()) == Some("nexbot")
        && let Some(home) = nexbot.parent()
    {
        return Some(home.to_path_buf());
    }
    #[cfg(unix)]
    {
        nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(legacy_uid))
            .ok()
            .flatten()
            .map(|u| u.dir)
    }
    #[cfg(not(unix))]
    {
        let _ = legacy_uid;
        None
    }
}

pub(crate) fn verify_all(
    base: &Path,
    mode: mode::Mode,
    label: &str,
    plist_path: &Path,
    data_path: &Path,
    owners: Owners,
) -> EnvResult<()> {
    let verified = verify_legacy_env(base, mode, label, plist_path, data_path, owners)?;
    verify_role_env_files(base, label, owners, &verified)
}

/// Reuse the pinned launcher grammar without making Node recovery depend on
/// the G/W environment or reading credentials from a service-owned directory.
#[cfg(unix)]
pub(super) fn return_service(
    base: &Path,
    mode: mode::Mode,
    label: &str,
    plist: &Path,
    data: &Path,
    uid: u32,
) -> EnvResult<PathBuf> {
    let drill = mode == mode::Mode::Drill;
    if !(if drill {
        private(plist, false, Some(0))
    } else {
        legacy_file(plist, uid)
    }) {
        return Err(Failure::Permission.into());
    }
    let pinned = base.join("launchd");
    let bytes = read_bounded(plist)?;
    verify_pinned_digest(
        &pinned.join(format!("{label}.sha256")),
        &sha(&bytes),
        Some(0),
    )?;
    let home = (!drill)
        .then(|| home_for_legacy(plist, data, uid))
        .flatten();
    let parsed = parse_launch_plist(&bytes, label, home.as_deref())?;
    match parsed.target {
        LaunchTarget::Launcher(path) if !drill && legacy_file(&path, uid) => {
            let bytes = read_bounded(&path)?;
            verify_pinned_digest(
                &pinned.join(format!("{label}.launcher.sha256")),
                &sha(&bytes),
                Some(0),
            )?;
            Ok(parse_launcher_script(&bytes, &path)?.service)
        }
        LaunchTarget::DirectNode
            if drill && parsed.service == Some(base.join("node/core/service.js")) =>
        {
            Ok(base.join("node/core/service.js"))
        }
        _ => Err(Failure::NodeIsolationProbeUnavailable.into()),
    }
}

pub(crate) fn verify_legacy_env(
    base: &Path,
    mode: mode::Mode,
    label: &str,
    plist_path: &Path,
    data_path: &Path,
    owners: Owners,
) -> EnvResult<VerifiedLegacy> {
    let is_drill = mode == mode::Mode::Drill;
    let plist_ok = if is_drill {
        private(plist_path, false, owners.root)
    } else {
        legacy_file(plist_path, owners.legacy)
    };
    if !plist_ok {
        return Err(Failure::Permission.into());
    }
    let plist_bytes = read_bounded(plist_path)?;
    let launchd = base.join("launchd");
    verify_pinned_digest(
        &launchd.join(format!("{label}.sha256")),
        &sha(&plist_bytes),
        owners.root,
    )?;

    let home = (!is_drill)
        .then(|| home_for_legacy(plist_path, data_path, owners.legacy))
        .flatten();
    let resolved = resolve_with_reader(
        &plist_bytes,
        label,
        home.as_deref(),
        base,
        is_drill,
        |path| {
            if !legacy_file(path, owners.legacy) {
                return Err(Failure::Permission.into());
            }
            read_bounded(path).map_err(EnvError::from)
        },
    )?;

    let launcher_pin = launchd.join(format!("{label}.launcher.sha256"));
    let env_pin = launchd.join(format!("{label}.runtime-env.sha256"));
    match (&resolved.launcher_sha256, &resolved.runtime_env_sha256) {
        (Some(launcher_sum), Some(env_sum)) => {
            verify_pinned_digest(&launcher_pin, launcher_sum, owners.root)?;
            verify_pinned_digest(&env_pin, env_sum, owners.root)?;
        }
        (None, None) => {
            ensure_absent(&launcher_pin)?;
            ensure_absent(&env_pin)?;
        }
        _ => return Err(Failure::InvalidConfig.into()),
    }

    Ok(VerifiedLegacy {
        shared_feishu_app_id: resolved.shared_feishu_app_id,
        public_origin: resolved.public_origin,
        google_credentials_sha256: resolved.google_credentials.map(|c| c.sha256),
        edge_env_sha256: sha(&resolved.edge_env),
        workspace_env_sha256: sha(&resolved.workspace_env),
        legacy_env_sha256: sha(&resolved.legacy_env),
        edge_keys: resolved.edge_keys,
        workspace_keys: resolved.workspace_keys,
        legacy_keys: resolved.legacy_keys,
    })
}

pub(crate) fn verify_role_env_files(
    base: &Path,
    label: &str,
    owners: Owners,
    verified: &VerifiedLegacy,
) -> EnvResult<()> {
    let launchd = base.join("launchd");
    let mut keys: BTreeSet<String> = BTreeSet::new();
    let mut failure: Option<Failure> = None;
    let mut note = |f: Failure| {
        failure.get_or_insert(f);
    };

    for (role, rel_path, owner, pin_suffix, expected_sha, expected_keys) in [
        (
            Role::Edge,
            "config/edge.env",
            owners.edge,
            "edge-env.sha256",
            &verified.edge_env_sha256,
            &verified.edge_keys,
        ),
        (
            Role::Workspace,
            "config/workspace.env",
            owners.work,
            "workspace-env.sha256",
            &verified.workspace_env_sha256,
            &verified.workspace_keys,
        ),
        (
            Role::Legacy,
            "legacy/legacy.env",
            Some(owners.legacy),
            "legacy-env.sha256",
            &verified.legacy_env_sha256,
            &verified.legacy_keys,
        ),
    ] {
        let path = base.join(rel_path);
        let pin = launchd.join(format!("{label}.{pin_suffix}"));
        if !private_mode(&path, owner, &[0o400, 0o600]) {
            note(Failure::Permission);
            continue;
        }
        let Ok(bytes) = read_bounded(&path) else {
            note(Failure::Permission);
            continue;
        };
        let actual_sha = sha(&bytes);
        if verify_pinned_digest(&pin, &actual_sha, owners.root).is_err()
            || actual_sha != *expected_sha
        {
            note(Failure::Stale);
        }
        match parse_strict_env_file(&bytes, role) {
            Ok(actual_keys) => {
                for (k, expected_val_sha) in expected_keys {
                    match actual_keys.get(k) {
                        None => {
                            note(Failure::InvalidConfig);
                            keys.insert(format!("missing:{}:{k}", role.tag()));
                        }
                        Some(actual_val_sha) if actual_val_sha != expected_val_sha => {
                            note(Failure::Stale);
                            keys.insert(format!("drift:{}:{k}", role.tag()));
                        }
                        Some(_) => {}
                    }
                }
                for k in actual_keys.keys() {
                    if !expected_keys.contains_key(k) {
                        note(Failure::InvalidConfig);
                        keys.insert(format!("extra:{}:{k}", role.tag()));
                    }
                }
            }
            Err(err) => {
                note(err.failure);
                keys.extend(err.keys);
            }
        }
    }

    let creds_pin = launchd.join(format!("{label}.google-credentials.sha256"));
    let work_creds = base.join("config/workspace-google-credentials.json");
    let legacy_creds = base.join("legacy/google-credentials.json");
    match &verified.google_credentials_sha256 {
        Some(expected_sha) => {
            let mut creds_ok = verify_pinned_digest(&creds_pin, expected_sha, owners.root).is_ok();
            for (path, owner) in [
                (&work_creds, owners.work),
                (&legacy_creds, Some(owners.legacy)),
            ] {
                if !private_mode(path, owner, &[0o400]) {
                    creds_ok = false;
                    continue;
                }
                let Ok(bytes) = read_bounded(path) else {
                    creds_ok = false;
                    continue;
                };
                if bytes.is_empty()
                    || serde_json::from_slice::<IgnoredAny>(&bytes).is_err()
                    || sha(&bytes) != *expected_sha
                {
                    creds_ok = false;
                }
            }
            if !creds_ok {
                note(Failure::Stale);
                keys.insert(GOOGLE_CREDS_KEY.to_owned());
            }
        }
        None => {
            if ensure_absent(&creds_pin).is_err()
                || ensure_absent(&work_creds).is_err()
                || ensure_absent(&legacy_creds).is_err()
            {
                note(Failure::Stale);
                keys.insert(format!("extra:{GOOGLE_CREDS_KEY}"));
            }
        }
    }

    match failure {
        None => Ok(()),
        Some(f) => Err(EnvError::with_keys(
            f,
            "role environment verification failed",
            keys.into_iter().collect(),
        )),
    }
}

fn parse_strict_env_file(bytes: &[u8], role: Role) -> EnvResult<BTreeMap<String, String>> {
    if bytes.is_empty() {
        return Ok(BTreeMap::new());
    }
    if bytes.len() > MAX_INPUT_BYTES || !bytes.ends_with(b"\n") {
        return Err(Failure::InvalidConfig.into());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Failure::InvalidConfig)?;
    if text.bytes().any(|b| b == 0 || b == b'\r') {
        return Err(Failure::InvalidConfig.into());
    }
    let mut seen = BTreeMap::new();
    let mut keys = BTreeSet::new();
    let mut failed = false;
    for line in text.strip_suffix('\n').unwrap_or(text).split('\n') {
        let Some((key, val)) = line.split_once('=') else {
            failed = true;
            continue;
        };
        if !valid_env_key(key) {
            failed = true;
            continue;
        }
        if val.contains(char::is_control) || (key == PATH_KEY && validate_legacy_path(val).is_err())
        {
            failed = true;
            keys.insert(format!("invalid:{}:{key}", role.tag()));
            continue;
        }
        if forbidden_env_key(role, key) {
            failed = true;
            keys.insert(format!("forbidden:{}:{key}", role.tag()));
            continue;
        }
        if seen.contains_key(key) {
            failed = true;
            keys.insert(format!("duplicate:{}:{key}", role.tag()));
            continue;
        }
        seen.insert(key.to_owned(), sha(val.as_bytes()));
    }
    if failed {
        return Err(EnvError::with_keys(
            Failure::InvalidConfig,
            "invalid role environment file",
            keys.into_iter().collect(),
        ));
    }
    Ok(seen)
}

// ---------------------------------------------------------------------------
// LaunchAgent plist parsing
// ---------------------------------------------------------------------------

fn parse_plist_value(plist: &[u8]) -> EnvResult<Value> {
    #[cfg(target_os = "macos")]
    {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let mut child = Command::new("/usr/bin/plutil")
            .env_clear()
            .args(["-convert", "json", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| EnvError::new(Failure::Process, "read old Core launch configuration"))?;
        let sent = child
            .stdin
            .take()
            .ok_or_else(|| EnvError::new(Failure::Process, "plist input"))?
            .write_all(plist);
        let out = child
            .wait_with_output()
            .map_err(|_| EnvError::new(Failure::Process, "read launch plist"))?;
        let data = Zeroizing::new(out.stdout);
        if sent.is_err() || !out.status.success() {
            return Err(invalid("invalid old Core launch configuration"));
        }
        serde_json::from_slice(&data).map_err(|_| invalid("old Core launch settings"))
    }
    #[cfg(all(test, not(target_os = "macos")))]
    {
        parse_xml_plist(plist)
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    {
        let _ = plist;
        Err(EnvError::new(
            Failure::Permission,
            "macOS launch configuration required",
        ))
    }
}

fn parse_launch_plist(
    plist: &[u8],
    expected_label: &str,
    home: Option<&Path>,
) -> EnvResult<ParsedPlist> {
    let value = parse_plist_value(plist)?;
    let dict = value
        .as_object()
        .ok_or_else(|| invalid("old Core launch plist must be a dictionary"))?;
    if dict.get("Label").and_then(Value::as_str) != Some(expected_label) {
        return Err(invalid("old Node launch label"));
    }
    let mut env = BTreeMap::new();
    if let Some(raw_env) = dict.get("EnvironmentVariables") {
        let map = raw_env
            .as_object()
            .ok_or_else(|| invalid("invalid plist EnvironmentVariables"))?;
        for (k, v) in map {
            if !valid_env_key(k) {
                return Err(invalid("invalid plist environment key"));
            }
            let s = v.as_str().ok_or_else(|| {
                invalid_key(
                    format!("invalid plist environment value for key {k}"),
                    format!("invalid:{k}"),
                )
            })?;
            env.insert(k.clone(), Zeroizing::new(s.to_owned()));
        }
    }
    let workdir = match dict.get("WorkingDirectory") {
        None => None,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| invalid("invalid plist WorkingDirectory"))?;
            Some(resolve_path(raw, None, home)?)
        }
    };
    let program = match dict.get("Program") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("invalid plist Program"))?,
        ),
    };
    let args: Vec<&str> = match dict.get("ProgramArguments") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or_else(|| invalid("invalid plist ProgramArguments"))?
            .iter()
            .map(|item| {
                item.as_str()
                    .ok_or_else(|| invalid("invalid plist ProgramArguments entry"))
            })
            .collect::<EnvResult<Vec<_>>>()?,
    };
    let (exec, rest): (&str, &[&str]) = match (program, args.as_slice()) {
        (Some(prog), [_, tail @ ..]) => (prog, tail),
        (Some(prog), []) => (prog, &[]),
        (None, [head, tail @ ..]) if !head.is_empty() => (head, tail),
        _ => {
            return Err(invalid(
                "missing Program or ProgramArguments in old Core plist",
            ));
        }
    };
    let target = classify_launch(exec, rest, workdir.as_deref(), home)?;
    #[cfg(unix)]
    let service = match rest {
        [path, "start", opts @ ..]
            if opts.contains(&"--account-workspaces") && Path::new(path).is_absolute() =>
        {
            Some(PathBuf::from(*path))
        }
        _ => None,
    };
    Ok(ParsedPlist {
        target,
        env,
        #[cfg(unix)]
        service,
    })
}

fn classify_launch(
    exec: &str,
    args: &[&str],
    workdir: Option<&Path>,
    home: Option<&Path>,
) -> EnvResult<LaunchTarget> {
    let base = file_name_lower(exec);
    if base == "env" {
        let Some((&first, tail)) = args.split_first() else {
            return Err(invalid("incomplete env launcher in old Core plist"));
        };
        if first.is_empty() || first.starts_with('-') || first.contains('=') {
            return Err(invalid("unsupported env arguments in old Core plist"));
        }
        return classify_launch(first, tail, workdir, home);
    }
    if is_python_binary(&base) {
        for &arg in args {
            if matches!(
                arg,
                "-u" | "-B" | "-E" | "-I" | "-O" | "-OO" | "-P" | "-s" | "-S" | "-v" | "-q"
            ) {
                continue;
            }
            if arg.starts_with('-') {
                return Err(invalid("unsupported python flags in old Core plist"));
            }
            let path = resolve_path(arg, workdir, home)?;
            if path.extension().and_then(|e| e.to_str()) != Some("py") {
                return Err(invalid("expected Python launcher script in old Core plist"));
            }
            return Ok(LaunchTarget::Launcher(path));
        }
        return Err(invalid("missing Python launcher script in old Core plist"));
    }
    if is_node_binary(&base) {
        return Ok(LaunchTarget::DirectNode);
    }
    if Path::new(exec).extension().and_then(|e| e.to_str()) == Some("py") {
        return Ok(LaunchTarget::Launcher(resolve_path(exec, workdir, home)?));
    }
    Err(invalid("unsupported old Core launcher program"))
}

fn file_name_lower(raw: &str) -> String {
    Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw)
        .to_ascii_lowercase()
}

fn is_python_binary(name: &str) -> bool {
    name == "python"
        || name == "python3"
        || name
            .strip_prefix("python3.")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_node_binary(name: &str) -> bool {
    name == "node"
        || name == "node.exe"
        || name
            .strip_prefix("node")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn resolve_path(raw: &str, base: Option<&Path>, home: Option<&Path>) -> EnvResult<PathBuf> {
    if raw.is_empty() || raw.contains(char::is_control) {
        return Err(invalid("invalid path"));
    }
    let path = if let Some(rest) = raw.strip_prefix("~/") {
        home.ok_or_else(|| invalid("missing user home"))?.join(rest)
    } else {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            base.ok_or_else(|| invalid("relative path"))?.join(p)
        }
    };
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid("unsafe path"));
    }
    Ok(path)
}

// ---------------------------------------------------------------------------
// Strict runtime-env.json parser (flat object, no duplicates, no value echo)
// ---------------------------------------------------------------------------

struct EnvScalar {
    value: Zeroizing<String>,
    is_string: bool,
}

fn is_numeric_env_key(key: &str) -> bool {
    matches!(key, "NEX_CORE_PORT" | "NEX_EMBEDDINGS_DIMENSIONS")
}

impl<'de> serde::Deserialize<'de> for EnvScalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ScalarVisitor;
        impl Visitor<'_> for ScalarVisitor {
            type Value = EnvScalar;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string or integer environment value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(EnvScalar {
                    value: Zeroizing::new(v.to_owned()),
                    is_string: true,
                })
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(EnvScalar {
                    value: Zeroizing::new(v),
                    is_string: true,
                })
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(EnvScalar {
                    value: Zeroizing::new(v.to_string()),
                    is_string: false,
                })
            }
        }
        deserializer.deserialize_any(ScalarVisitor)
    }
}

struct RuntimeEnvMap(BTreeMap<String, Zeroizing<String>>);

impl<'de> serde::Deserialize<'de> for RuntimeEnvMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EnvVisitor;
        impl<'de> Visitor<'de> for EnvVisitor {
            type Value = RuntimeEnvMap;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a flat JSON object of environment variables")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut entries = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !valid_env_key(&key) {
                        return Err(de::Error::custom("invalid environment key"));
                    }
                    if entries.contains_key(&key) {
                        return Err(de::Error::custom("duplicate key"));
                    }
                    let val: EnvScalar = map
                        .next_value()
                        .map_err(|_| de::Error::custom("invalid value type"))?;
                    if !val.is_string && !is_numeric_env_key(&key) {
                        return Err(de::Error::custom("invalid value type"));
                    }
                    entries.insert(key, val.value);
                }
                Ok(RuntimeEnvMap(entries))
            }
        }
        deserializer.deserialize_map(EnvVisitor)
    }
}

fn parse_runtime_env_map(bytes: &[u8]) -> EnvResult<BTreeMap<String, Zeroizing<String>>> {
    let parsed: RuntimeEnvMap =
        serde_json::from_slice(bytes).map_err(|_| invalid("invalid runtime-env.json"))?;
    Ok(parsed.0)
}

// ---------------------------------------------------------------------------
// Minimal XML plist parser (used only in non-macOS test builds)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) fn parse_xml_plist(bytes: &[u8]) -> EnvResult<Value> {
    let raw = std::str::from_utf8(bytes).map_err(|_| invalid("expected UTF-8 XML plist"))?;
    let mut p = XmlParser::new(raw.strip_prefix('\u{feff}').unwrap_or(raw));
    p.skip_prolog()?;
    p.expect_open_tag("plist")?;
    p.skip_ws_and_comments()?;
    let value = p.parse_value()?;
    p.skip_ws_and_comments()?;
    p.expect_close_tag("plist")?;
    p.skip_ws_and_comments()?;
    if !p.rest().is_empty() {
        return Err(invalid("trailing XML plist content"));
    }
    Ok(value)
}

#[cfg(test)]
struct XmlParser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

#[cfg(test)]
impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }
    fn skip_ws_and_comments(&mut self) -> EnvResult<()> {
        loop {
            let trimmed = self.rest().trim_start();
            self.pos = self.src.len() - trimmed.len();
            if self.rest().starts_with("<!--") {
                let end = self
                    .rest()
                    .find("-->")
                    .ok_or_else(|| invalid("unclosed XML comment"))?;
                self.pos += end + 3;
                continue;
            }
            break;
        }
        Ok(())
    }
    fn skip_prolog(&mut self) -> EnvResult<()> {
        loop {
            self.skip_ws_and_comments()?;
            if self.rest().starts_with("<?") {
                let end = self
                    .rest()
                    .find("?>")
                    .ok_or_else(|| invalid("unclosed XML declaration"))?;
                self.pos += end + 2;
            } else if self.rest().starts_with("<!DOCTYPE") {
                let end = self
                    .rest()
                    .find('>')
                    .ok_or_else(|| invalid("unclosed XML doctype"))?;
                self.pos += end + 1;
            } else {
                break;
            }
        }
        Ok(())
    }
    fn read_tag(&mut self) -> EnvResult<(String, bool, bool)> {
        self.skip_ws_and_comments()?;
        if !self.rest().starts_with('<') {
            return Err(invalid("expected XML tag"));
        }
        let close = self
            .rest()
            .find('>')
            .ok_or_else(|| invalid("unclosed XML tag"))?;
        let inner = self.rest()[1..close].trim();
        self.pos += close + 1;
        if let Some(name) = inner.strip_prefix('/') {
            return Ok((name.trim().to_owned(), true, false));
        }
        let self_closing = inner.ends_with('/');
        let name = inner
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .ok_or_else(|| invalid("empty XML tag"))?;
        Ok((name.to_owned(), false, self_closing))
    }
    fn expect_open_tag(&mut self, expected: &str) -> EnvResult<()> {
        let (tag, closing, self_closing) = self.read_tag()?;
        if closing || self_closing || tag != expected {
            return Err(invalid("unexpected XML tag"));
        }
        Ok(())
    }
    fn expect_close_tag(&mut self, expected: &str) -> EnvResult<()> {
        let (tag, closing, _) = self.read_tag()?;
        if !closing || tag != expected {
            return Err(invalid("unexpected XML closing tag"));
        }
        Ok(())
    }
    fn read_text_until_close(&mut self, tag: &str) -> EnvResult<String> {
        let close = format!("</{tag}>");
        let end = self
            .rest()
            .find(&close)
            .ok_or_else(|| invalid("missing XML closing tag"))?;
        let text = &self.rest()[..end];
        self.pos += end + close.len();
        unescape_xml(text)
    }
    fn parse_value(&mut self) -> EnvResult<Value> {
        if self.depth >= 32 {
            return Err(invalid("XML plist nested too deeply"));
        }
        let (tag, closing, self_closing) = self.read_tag()?;
        if closing {
            return Err(invalid("unexpected XML closing tag"));
        }
        self.depth += 1;
        let result = match tag.as_str() {
            "true" if self_closing => Ok(Value::Bool(true)),
            "false" if self_closing => Ok(Value::Bool(false)),
            "string" | "date" | "data" => Ok(Value::String(if self_closing {
                String::new()
            } else {
                self.read_text_until_close(&tag)?
            })),
            "integer" => self
                .read_text_until_close("integer")?
                .trim()
                .parse::<i64>()
                .map(|n| Value::Number(n.into()))
                .map_err(|_| invalid("invalid plist integer")),
            "real" => self
                .read_text_until_close("real")?
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
                .ok_or_else(|| invalid("invalid plist real")),
            "array" if self_closing => Ok(Value::Array(Vec::new())),
            "array" => {
                let mut items = Vec::new();
                loop {
                    self.skip_ws_and_comments()?;
                    if self.rest().starts_with("</array>") {
                        self.pos += "</array>".len();
                        break;
                    }
                    items.push(self.parse_value()?);
                }
                Ok(Value::Array(items))
            }
            "dict" if self_closing => Ok(Value::Object(serde_json::Map::new())),
            "dict" => {
                let mut map = serde_json::Map::new();
                loop {
                    self.skip_ws_and_comments()?;
                    if self.rest().starts_with("</dict>") {
                        self.pos += "</dict>".len();
                        break;
                    }
                    self.expect_open_tag("key")?;
                    let key = self.read_text_until_close("key")?;
                    self.skip_ws_and_comments()?;
                    let value = self.parse_value()?;
                    map.insert(key, value);
                }
                Ok(Value::Object(map))
            }
            _ => Err(invalid("unsupported plist element")),
        };
        self.depth -= 1;
        result
    }
}

#[cfg(test)]
fn unescape_xml(s: &str) -> EnvResult<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        rest = &rest[idx + 1..];
        let semi = rest
            .find(';')
            .ok_or_else(|| invalid("unterminated XML entity"))?;
        let entity = &rest[..semi];
        rest = &rest[semi + 1..];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                let code = u32::from_str_radix(&e[2..], 16)
                    .map_err(|_| invalid("invalid hex XML entity"))?;
                out.push(
                    char::from_u32(code).ok_or_else(|| invalid("invalid Unicode code point"))?,
                );
            }
            e if e.starts_with('#') => {
                let code: u32 = e[1..]
                    .parse()
                    .map_err(|_| invalid("invalid numeric XML entity"))?;
                out.push(
                    char::from_u32(code).ok_or_else(|| invalid("invalid Unicode code point"))?,
                );
            }
            _ => return Err(invalid("unknown XML entity")),
        }
    }
    out.push_str(rest);
    Ok(out)
}
