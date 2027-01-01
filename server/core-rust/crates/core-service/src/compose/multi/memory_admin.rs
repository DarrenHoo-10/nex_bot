//! Private memory control for the single bot-admin site. No browser routes or login.
use super::{MultiWorkspaceHost, config};
use crate::http;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, State},
    http::StatusCode,
    routing::{get, put},
};
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        identity::now,
        models::{
            ModelConfig, Selection,
            network::{self, Network, Purpose},
        },
    },
};
use core_store::Store;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) struct Reader(pub(crate) WorkspaceContext);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    // Read old catalogs without binding the former port or opening a login token.
    #[serde(default, rename = "listen")]
    _legacy_listen: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "operator_token_file")]
    _legacy_token: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    profiles: Vec<Profile>,
    #[serde(default)]
    muse: Vec<Muse>,
}

// Provision a dedicated external bot in a separate admin workspace. No
// browser can redirect a task to another principal or enlarge its scope.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Muse {
    pub id: String,
    pub label: String,
    pub workspace: Uuid,
    pub bot: String,
    pub isolated_sessions: bool,
    #[serde(default)]
    pub allowed_workspaces: BTreeSet<Uuid>,
    #[serde(default)]
    pub public: bool,
}
impl Muse {
    pub(crate) fn worker_key(&self) -> String {
        core_domain::legacy_digest::hash(&format!("{}:{}:{}", self.workspace, self.id, self.bot))
    }
    pub fn accepts(&self, wid: Uuid) -> bool {
        self.isolated_sessions
            && self.workspace != wid
            && (self.public || self.allowed_workspaces.contains(&wid))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    id: String,
    label: String,
    provider: String,
    model: String,
    endpoint: String,
    api_key_file: PathBuf,
    context_window: u32,
    max_output_tokens: u32,
    #[serde(default = "default_background_timeout")]
    background_timeout_seconds: u64,
}

fn default_background_timeout() -> u64 {
    60
}

struct Loaded {
    profile: Profile,
    secret: Zeroizing<String>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    version: i64,
    enabled: bool,
    profile_id: Option<String>,
    #[serde(default = "batch_default")]
    batch_tokens: usize,
    #[serde(default = "workers_default")]
    concurrency: usize,
}
fn batch_default() -> usize {
    12_000
}
fn workers_default() -> usize {
    1
}
impl Choice {
    fn bounds(&self) -> bool {
        (1..=4).contains(&self.concurrency)
            && matches!(self.batch_tokens, 10_000 | 12_000 | 14_000 | 16_000)
    }
}
pub(crate) fn tuning() -> (usize, usize) {
    if let Some(p) = PLATFORM.get() {
        let s = p.selected.borrow();
        if s.bounds() {
            return (s.batch_tokens, s.concurrency);
        }
    }
    (batch_default(), workers_default())
}

struct Platform {
    muse: Vec<Muse>,
    profiles: Vec<Loaded>,
    state_file: PathBuf,
    selected: watch::Sender<Choice>,
    publishing: Arc<Semaphore>,
    reports: Semaphore,
}

static PLATFORM: OnceLock<Platform> = OnceLock::new();
const MAX_VERSION: i64 = 9_007_199_254_740_991;

fn read_private(path: &Path) -> Result<Zeroizing<String>> {
    config::private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
    config::read(path)
}

impl Platform {
    fn load(path: &Path) -> Result<Self> {
        let catalog: Catalog =
            serde_json::from_str(&read_private(path)?).map_err(|_| CoreError::Invalid)?;
        if catalog.profiles.len() > 64 {
            return Err(CoreError::Invalid);
        }
        let mut profiles = Vec::new();
        let mut ids = BTreeSet::new();
        let network = Network::Public {
            exceptions: Vec::new(),
        };
        for mut p in catalog.profiles {
            if p.id.is_empty()
                || p.id.len() > 64
                || !p
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !ids.insert(p.id.clone())
                || p.model.trim().is_empty()
                || p.model.len() > 200
                || p.model.chars().any(char::is_control)
                || p.label.trim().is_empty()
                || p.label.len() > 128
                || p.label.chars().any(char::is_control)
                || !matches!(p.provider.as_str(), "openai" | "anthropic")
                || !(8192..=2_000_000).contains(&p.context_window)
                || !(256..=4096).contains(&p.max_output_tokens)
                || !(10..=120).contains(&p.background_timeout_seconds)
            {
                return Err(CoreError::Invalid);
            }
            p.endpoint = network::endpoint(&Value::String(p.endpoint), &network, Purpose::Save)?;
            let raw = read_private(&p.api_key_file)?;
            let key = raw.trim();
            if key.is_empty() || key.len() > 8192 || key.chars().any(char::is_control) {
                return Err(CoreError::Invalid);
            }
            profiles.push(Loaded {
                profile: p,
                secret: Zeroizing::new(key.to_owned()),
            });
        }
        let mut bindings = BTreeSet::new();
        if catalog.muse.len() > 32 {
            return Err(CoreError::Invalid);
        }
        for m in &catalog.muse {
            if m.id.is_empty()
                || m.id.len() > 64
                || !m
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                || !ids.insert(m.id.clone())
                || !bindings.insert((m.workspace, m.bot.clone()))
                || m.label.trim().is_empty()
                || m.label.len() > 128
                || m.label.chars().any(char::is_control)
                || m.bot.is_empty()
                || m.bot.len() > 128
                || m.workspace.is_nil()
                || !m.isolated_sessions
            {
                return Err(CoreError::Invalid);
            }
        }
        let state_file = path
            .parent()
            .ok_or(CoreError::Invalid)?
            .join("memory-platform-active.json");
        if state_file == path
            || profiles
                .iter()
                .any(|p| p.profile.api_key_file == state_file)
        {
            return Err(CoreError::Invalid);
        }
        let selected: Choice = match state_file.symlink_metadata() {
            Ok(_) => {
                serde_json::from_str(&read_private(&state_file)?).map_err(|_| CoreError::Invalid)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Choice {
                enabled: false,
                version: 0,
                profile_id: None,
                batch_tokens: batch_default(),
                concurrency: workers_default(),
            },
            Err(_) => return Err(CoreError::Invalid),
        };
        if !selected.bounds()
            || !(0..=MAX_VERSION).contains(&selected.version)
            || (selected.enabled && selected.version == 0)
        {
            return Err(CoreError::Invalid);
        }
        let (selected, _) = watch::channel(selected);
        Ok(Self {
            muse: catalog.muse,
            profiles,
            state_file,
            selected,
            publishing: Arc::new(Semaphore::new(1)),
            reports: Semaphore::new(2),
        })
    }

    fn active(&self, s: &Choice) -> Option<&Loaded> {
        if !s.enabled {
            return None;
        }
        let id = s.profile_id.as_deref()?;
        self.profiles.iter().find(|p| p.profile.id == id)
    }
}

// Public user responses must use this projection exclusively, never the provider credentials.
pub(crate) fn dedicated(wid: Uuid, bot: &str) -> bool {
    PLATFORM
        .get()
        .is_some_and(|p| p.muse.iter().any(|m| m.workspace == wid && m.bot == bot))
}

// A paused or replaced worker may still return a previously claimed job.
pub(crate) fn bound_muse(wid: Uuid, bot: &str) -> Option<&'static Muse> {
    PLATFORM
        .get()?
        .muse
        .iter()
        .find(|m| m.workspace == wid && m.bot == bot)
}
pub(crate) fn known_worker(key: &str, owner: Uuid) -> bool {
    PLATFORM.get().is_some_and(|p| {
        p.muse
            .iter()
            .any(|m| m.worker_key() == key && m.accepts(owner))
    })
}
pub(crate) fn active_muse() -> Option<(&'static Muse, i64)> {
    let p = PLATFORM.get()?;
    let s = p.selected.borrow();
    if !s.enabled {
        return None;
    }
    let id = s.profile_id.as_deref()?;
    Some((p.muse.iter().find(|m| m.id == id)?, s.version))
}

pub(crate) fn availability() -> Option<(String, String, i64)> {
    if let Some((m, v)) = active_muse() {
        return Some((m.label.clone(), "Muse".into(), v));
    }
    let p = PLATFORM.get()?;
    let s = p.selected.borrow();
    let m = &p.active(&s)?.profile;
    Some((m.label.clone(), m.model.clone(), s.version))
}

pub(crate) fn window() -> Option<usize> {
    if active_muse().is_some() {
        return Some(tuning().0 * 2);
    }
    let p = PLATFORM.get()?;
    Some(p.active(&p.selected.borrow())?.profile.context_window as usize)
}

pub(crate) fn background_timeout(version: i64) -> Result<Duration> {
    let p = PLATFORM.get().ok_or(CoreError::Busy)?;
    let s = p.selected.borrow();
    if s.version != version {
        return Err(CoreError::Busy);
    }
    let m = p.active(&s).ok_or(CoreError::Busy)?;
    Ok(Duration::from_secs(m.profile.background_timeout_seconds))
}

pub(crate) fn model() -> Result<ModelConfig> {
    let p = PLATFORM.get().ok_or(CoreError::MissingService)?;
    let s = p.selected.borrow();
    let loaded = p.active(&s).ok_or(CoreError::MissingService)?;
    let m = &loaded.profile;
    Ok(ModelConfig {
        selection: Selection {
            connection_id: format!("platform:{}", m.id),
            provider: m.provider.clone(),
            endpoint: m.endpoint.clone(),
            model: m.model.clone(),
            reasoning: "off".to_owned(),
            bot_default: false,
        },
        api_key: loaded.secret.clone(),
        version: s.version,
        image_input: false,
        context_window: i64::from(m.context_window),
        max_output_tokens: i64::from(m.max_output_tokens),
        context_budget: i64::from(m.context_window - m.max_output_tokens),
        ratio: 1.0,
        samples: 0,
        trusted: false,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    days: i64,
}

type WebResult<T> = std::result::Result<T, StatusCode>;

async fn read_one(state: Arc<http::AppState>, start: i64, end: i64) -> Result<(Vec<Value>, Value)> {
    let ctx = state.service::<Reader>()?;
    let mut tx = state.store()?.read(&ctx.0).await?;
    let usage = tx.platform_memory_usage(start, end).await?;
    let mut backlog = tx.knowledge_backlog(Some(start), end).await?;
    backlog["workspaceId"] = json!(ctx.0.wid());
    if backlog["replanReady"] == true {
        backlog["retryKey"] = json!(retry_key(ctx.0.wid()));
    }
    backlog["trend"] = tx.knowledge_trend(end).await?;
    Ok((usage, backlog))
}

async fn overview(
    State(host): State<Arc<MultiWorkspaceHost>>,
    Query(range): Query<Range>,
) -> WebResult<Json<Value>> {
    if !matches!(range.days, 1 | 7 | 30) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let platform = PLATFORM.get().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let _permit = platform
        .reports
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let end = now();
    let start = end - range.days * 86_400_000;
    let (workspaces, mut missing) = {
        let slots = host.slots.read().await;
        let ready: Vec<_> = slots
            .values()
            .filter(|s| s.ready())
            .map(|s| s.state.clone())
            .collect();
        let count = slots.len() - ready.len();
        (ready, count)
    };
    let mut reads =
        stream::iter(workspaces)
            .map(|state| async move {
                timeout(Duration::from_secs(2), read_one(state, start, end)).await
            })
            .buffer_unordered(4);
    let mut rows = Vec::new();
    let mut backlog = Vec::new();
    while let Some(result) = reads.next().await {
        match result {
            Ok(Ok((data, queue))) => {
                rows.extend(data);
                backlog.push(queue);
            }
            _ => missing += 1,
        }
    }
    let mut profiles: Vec<_> = platform
        .profiles
        .iter()
        .map(|s| {
            let p = &s.profile;
            json!({"id":p.id,"label":p.label,"model":p.model,"provider":p.provider})
        })
        .collect();
    profiles.extend(
        platform
            .muse
            .iter()
            .map(|m| json!({"id":m.id,"label":m.label,"model":"Muse","provider":"muse"})),
    );
    let config = platform.selected.borrow().clone();
    Ok(Json(
        json!({"profiles":profiles,"config":config,"rows":rows,"backlog":backlog,
        "executor":crate::compose::platform_jobs::health(),"incompleteWorkspaces":missing,"start":start,"end":end}),
    ))
}

// No provider choices, endpoints or keys are accepted from a user workspace.
async fn configure(Json(mut proposed): Json<Choice>) -> WebResult<StatusCode> {
    let platform = PLATFORM.get().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let permit = platform
        .publishing
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::CONFLICT)?;
    let selected = platform.selected.borrow().clone();
    if proposed.version != selected.version || selected.version >= MAX_VERSION {
        return Err(StatusCode::CONFLICT);
    }
    if !proposed.bounds()
        || (proposed.enabled && proposed.profile_id.is_none())
        || proposed.profile_id.as_ref().is_some_and(|id| {
            !platform.profiles.iter().any(|p| p.profile.id == *id)
                && !platform.muse.iter().any(|m| m.id == *id)
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    proposed.version += 1;
    // Finish persistence even if the browser closes after submitting the update.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let path = &platform.state_file;
        let tmp = path.with_file_name(format!(".memory-{}.tmp", Uuid::new_v4()));
        let bytes = serde_json::to_vec(&proposed).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        config::write_private(&tmp, &bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        eprintln!(
            "memory platform updated version={} enabled={}",
            proposed.version, proposed.enabled
        );
        platform.selected.send_replace(proposed);
        crate::compose::platform_jobs::reconfigured();
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)
                .and_then(|f| f.sync_all())
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

// This router has no HTTP listener on a network interface. It is reachable
// only by the local ingress through a socket in the private catalog directory.
#[cfg(unix)]
fn router(host: Arc<MultiWorkspaceHost>) -> Router {
    Router::new()
        .route("/overview", get(overview))
        .route("/retry", put(retry))
        .route("/config", put(configure))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(host)
}

#[cfg(unix)]
pub(super) struct Control {
    listener: tokio::net::UnixListener,
    socket: SocketPath,
}

#[cfg(unix)]
struct SocketPath(PathBuf, std::fs::Metadata);

#[cfg(unix)]
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = http::private_socket::remove_same_socket(&self.0, &self.1);
    }
}

#[cfg(unix)]
impl Control {
    async fn bind(path: PathBuf) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        // W has already claimed both configured listeners and checked the private
        // catalog directory. Reuse its socket ownership checks on recovery.
        http::private_socket::remove_stale_socket(&path).await?;
        let listener = tokio::net::UnixListener::bind(&path)?;
        let meta = path.symlink_metadata()?;
        let socket = SocketPath(path, meta);
        std::fs::set_permissions(&socket.0, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self { listener, socket })
    }
}

#[cfg(not(unix))]
pub(super) struct Control;

pub(super) async fn bind() -> io::Result<Option<Control>> {
    let Some(file) = std::env::var_os("CORE_MEMORY_PLATFORM_FILE") else {
        return Ok(None);
    };
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(io::Error::other(
            "platform memory requires a Unix control socket",
        ))
    }
    #[cfg(unix)]
    {
        let path = Path::new(&file);
        let platform = Platform::load(path)
            .map_err(|_| io::Error::other("invalid memory platform configuration"))?;
        let control = Control::bind(path.with_file_name("memory-control.sock")).await?;
        PLATFORM
            .set(platform)
            .map_err(|_| io::Error::other("memory platform already configured"))?;
        Ok(Some(control))
    }
}

pub(super) async fn serve(
    control: Option<Control>,
    host: Arc<MultiWorkspaceHost>,
) -> io::Result<()> {
    let Some(control) = control else {
        return Ok(());
    };
    #[cfg(not(unix))]
    {
        let _ = (control, host);
        Err(io::Error::other("unsupported platform memory transport"))
    }
    #[cfg(unix)]
    {
        let _cancel = host.shutdown.clone().drop_guard();
        let result = http::serve(
            control.listener,
            router(host.clone()),
            host.shutdown.clone(),
        )
        .await;
        drop(control.socket);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_catalog_does_not_require_an_operator_token_or_listener() {
        assert!(serde_json::from_value::<Catalog>(json!({"profiles":[]})).is_ok());
        assert!(
            serde_json::from_value::<Catalog>(
                json!({"listen":"127.0.0.1:1","operator_token_file":"unused","profiles":[]})
            )
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn control_socket_does_not_replace_a_file_or_live_listener() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::path::Path::new("/tmp").join(Uuid::new_v4().simple().to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("control.sock");
        std::fs::write(&path, b"keep").unwrap();
        assert!(Control::bind(path.clone()).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        std::fs::remove_file(&path).unwrap();
        let bound = Control::bind(path.clone()).await.unwrap();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(Control::bind(path.clone()).await.is_err());
        drop(bound);
        assert!(!path.exists());
        drop(tokio::net::UnixListener::bind(&path).unwrap());
        drop(Control::bind(path.clone()).await.unwrap());
        assert!(!path.exists());
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn independent_background_budget_defaults_to_one_minute() {
        let profile: Profile = serde_json::from_value(json!({
            "id":"primary","label":"test","provider":"openai","model":"model",
            "endpoint":"https://example.invalid/v1","api_key_file":"/private/key",
            "context_window":32000,"max_output_tokens":1024
        }))
        .unwrap();
        assert_eq!(profile.background_timeout_seconds, 60);
    }
    #[test]
    fn a_browser_cannot_change_the_provider_contract() {
        assert!(
            serde_json::from_value::<Choice>(json!({"version":1,"enabled":true,
            "profileId":"a","endpoint":"https://example.invalid"}))
            .is_err()
        );
    }
}

fn retry_key(wid: Uuid) -> String {
    static NONCE: OnceLock<Uuid> = OnceLock::new();
    core_domain::legacy_digest::hash(&format!("{}:{}", NONCE.get_or_init(Uuid::new_v4), wid))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Retry {
    retry_key: String,
    before: i64,
}

async fn retry(
    State(host): State<Arc<MultiWorkspaceHost>>,
    Json(body): Json<Retry>,
) -> WebResult<StatusCode> {
    use core_domain::ports::Call;
    use core_store::WriteTx;
    let slot = host
        .slots
        .read()
        .await
        .values()
        .find(|s| s.ready() && retry_key(s.wid) == body.retry_key)
        .map(|s| s.state.clone())
        .ok_or(StatusCode::CONFLICT)?;
    let result: Result<u64> = async {
        let store = slot.store()?;
        let ctx = slot.service::<Reader>()?;
        let fence = ctx
            .0
            .claim(
                store,
                &Call {
                    deadline: tokio::time::Instant::now() + Duration::from_secs(3),
                    cancel: store.revoked(),
                },
            )
            .await?;
        let mut tx = store.write(&ctx.0, &fence).await?;
        let n = tx.replan_knowledge(body.before).await?;
        tx.commit().await?;
        Ok(n)
    }
    .await;
    match result {
        Ok(n) => {
            eprintln!("knowledge admin replan count={n}");
            Ok(StatusCode::NO_CONTENT)
        }
        Err(CoreError::Conflict) => Err(StatusCode::CONFLICT),
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

#[cfg(test)]
mod execution_tests {
    use super::*;
    #[test]
    fn existing_configs_do_not_opt_into_shared_processing() {
        let choice: Choice = serde_json::from_value(json!({"enabled":false,"version":0})).unwrap();
        assert_eq!((choice.batch_tokens, choice.concurrency), (12_000, 1));
        assert!(choice.bounds());
        assert!(
            serde_json::from_value::<Choice>(
                json!({"enabled":true,"version":1,"workspace":"other"})
            )
            .is_err()
        );
        for (batch, n) in [(1, 1), (16_001, 1), (12_000, 0), (10_000, 5)] {
            let invalid: Choice = serde_json::from_value(
                json!({"enabled":true,"version":2,"batchTokens":batch,"concurrency":n}),
            )
            .unwrap();
            assert!(!invalid.bounds());
        }
    }
    #[test]
    fn platform_worker_denies_unknown_owners_and_self() {
        let w = Uuid::new_v4();
        let allowed = Uuid::new_v4();
        let mut worker = Muse {
            id: "fixture".into(),
            label: "fixture".into(),
            bot: "worker".into(),
            workspace: w,
            allowed_workspaces: BTreeSet::from([allowed]),
            isolated_sessions: true,
            public: false,
        };
        assert!(!worker.accepts(w));
        assert!(worker.accepts(allowed));
        assert!(!worker.accepts(Uuid::new_v4()));
        worker.isolated_sessions = false;
        worker.public = true;
        assert!(!worker.accepts(allowed));
    }
}
