//! Optional platform memory service. Only the dedicated loopback listener
//! can manage it. The existing signed G/W control protocol is unchanged.
use super::{MultiWorkspaceHost, config};
use crate::{compose::admission, http};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use core_domain::{
    CoreError, Result,
    access::WorkspaceContext,
    domains::{
        identity::{Key, now},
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
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, watch},
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) struct Reader(pub(crate) WorkspaceContext);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    listen: SocketAddr,
    operator_token_file: PathBuf,
    #[serde(default)]
    profiles: Vec<Profile>,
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

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    version: i64,
    enabled: bool,
    profile_id: Option<String>,
}

struct Platform {
    operator: Key,
    profiles: Vec<Loaded>,
    state_file: PathBuf,
    selected: watch::Sender<Choice>,
    publishing: Arc<Semaphore>,
    reports: Semaphore,
}

static PLATFORM: OnceLock<Platform> = OnceLock::new();
const MAX_VERSION: i64 = 9_007_199_254_740_991;
const ADDRESS: &str = "127.0.0.1";

fn read_private(path: &Path) -> Result<Zeroizing<String>> {
    config::private_dir(path.parent().ok_or(CoreError::Invalid)?)?;
    config::read(path)
}

fn parse_operator(s: &str) -> Result<Key> {
    if s.len() != 43 {
        return Err(CoreError::Invalid);
    }
    let raw = Zeroizing::new(URL_SAFE_NO_PAD.decode(s).map_err(|_| CoreError::Invalid)?);
    Key::new(&raw)
}

impl Platform {
    fn load(path: &Path, host: &MultiWorkspaceHost) -> Result<(Self, SocketAddr)> {
        let catalog: Catalog =
            serde_json::from_str(&read_private(path)?).map_err(|_| CoreError::Invalid)?;
        if !admission::endpoint(catalog.listen)
            || catalog.listen.ip() != std::net::Ipv4Addr::LOCALHOST
            || catalog.profiles.is_empty()
            || catalog.profiles.len() > 64
        {
            return Err(CoreError::Invalid);
        }
        let token = read_private(&catalog.operator_token_file)?;
        let operator = parse_operator(token.trim())?;
        if [&host.incoming, &host.bridge, &host.admin]
            .iter()
            .any(|key| key.same_as(&operator))
        {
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
            if key.is_empty()
                || key.len() > 8192
                || key.chars().any(char::is_control)
                || key == token.trim()
            {
                return Err(CoreError::Invalid);
            }
            profiles.push(Loaded {
                profile: p,
                secret: Zeroizing::new(key.to_owned()),
            });
        }
        let state_file = path
            .parent()
            .ok_or(CoreError::Invalid)?
            .join("memory-platform-active.json");
        if state_file == path
            || state_file == catalog.operator_token_file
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
            Err(e) if e.kind() == io::ErrorKind::NotFound => Choice::default(),
            Err(_) => return Err(CoreError::Invalid),
        };
        if !(0..=MAX_VERSION).contains(&selected.version)
            || (selected.enabled && selected.version == 0)
        {
            return Err(CoreError::Invalid);
        }
        let (selected, _) = watch::channel(selected);
        Ok((
            Self {
                operator,
                profiles,
                state_file,
                selected,
                publishing: Arc::new(Semaphore::new(1)),
                reports: Semaphore::new(2),
            },
            catalog.listen,
        ))
    }

    fn active(&self, s: &Choice) -> Option<&Loaded> {
        if !s.enabled {
            return None;
        }
        let id = s.profile_id.as_deref()?;
        self.profiles.iter().find(|p| p.profile.id == id)
    }

    fn authorize(&self, h: &HeaderMap) -> bool {
        if h.contains_key(header::COOKIE) || h.get_all(header::AUTHORIZATION).iter().count() != 1 {
            return false;
        }
        h.get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .and_then(|s| parse_operator(s).ok())
            .is_some_and(|ref k| self.operator.same_as(k))
    }
}

// Public user responses must use this projection exclusively, never the provider credentials.
pub(crate) fn availability() -> Option<(String, String, i64)> {
    let p = PLATFORM.get()?;
    let s = p.selected.borrow();
    let m = &p.active(&s)?.profile;
    Some((m.label.clone(), m.model.clone(), s.version))
}

pub(crate) fn window() -> Option<usize> {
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

async fn read_one(state: Arc<http::AppState>, start: i64, end: i64) -> Result<Vec<Value>> {
    let ctx = state.service::<Reader>()?;
    let mut tx = state.store()?.read(&ctx.0).await?;
    tx.platform_memory_usage(start, end).await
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
    while let Some(result) = reads.next().await {
        match result {
            Ok(Ok(data)) => rows.extend(data),
            _ => missing += 1,
        }
    }
    let profiles: Vec<_> = platform
        .profiles
        .iter()
        .map(|s| {
            let p = &s.profile;
            json!({"id":p.id,"label":p.label,"model":p.model,"provider":p.provider})
        })
        .collect();
    let config = platform.selected.borrow().clone();
    Ok(Json(
        json!({"profiles":profiles,"config":config,"rows":rows,"incompleteWorkspaces":missing,"start":start,"end":end}),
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
    if (proposed.enabled && proposed.profile_id.is_none())
        || proposed
            .profile_id
            .as_ref()
            .is_some_and(|id| !platform.profiles.iter().any(|p| p.profile.id == *id))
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

async fn guard(request: Request, next: Next) -> Response {
    let h = request.headers();
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let local = host.split_once(':').map_or(host, |(s, _)| s);
    let valid_origin = h
        .get(header::ORIGIN)
        .is_none_or(|v| v.to_str().ok() == Some(format!("http://{host}").as_str()));
    let api = request.uri().path().starts_with("/memory-admin/api/");
    let mut response = if !(local == ADDRESS || local == "localhost") || !valid_origin {
        StatusCode::FORBIDDEN.into_response()
    } else if api && !PLATFORM.get().is_some_and(|p| p.authorize(h)) {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"));
    response
}
fn router(host: Arc<MultiWorkspaceHost>) -> Router {
    Router::new()
        .route(
            "/memory-admin/",
            get(|| async { axum::response::Html(include_str!("memory_admin/index.html")) }),
        )
        .route(
            "/memory-admin/admin.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("memory_admin/admin.js"),
                )
            }),
        )
        .route(
            "/memory-admin/admin.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("memory_admin/admin.css"),
                )
            }),
        )
        .route("/memory-admin/api/overview", get(overview))
        .route("/memory-admin/api/config", put(configure))
        .layer(DefaultBodyLimit::max(2048))
        .layer(middleware::from_fn(guard))
        .with_state(host)
}

pub(super) async fn bind(host: &MultiWorkspaceHost) -> io::Result<Option<TcpListener>> {
    let Some(file) = std::env::var_os("CORE_MEMORY_PLATFORM_FILE") else {
        return Ok(None);
    };
    let (platform, address) = Platform::load(Path::new(&file), host)
        .map_err(|_| io::Error::other("invalid memory platform configuration"))?;
    let listener = TcpListener::bind(address).await?;
    PLATFORM
        .set(platform)
        .map_err(|_| io::Error::other("memory platform already configured"))?;
    Ok(Some(listener))
}

pub(super) async fn serve(
    listener: Option<TcpListener>,
    host: Arc<MultiWorkspaceHost>,
) -> io::Result<()> {
    let Some(listener) = listener else {
        return Ok(());
    };
    let _cancel = host.shutdown.clone().drop_guard();
    http::serve(listener, router(host.clone()), host.shutdown.clone()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn operator_token_must_be_a_dedicated_32_byte_key() {
        assert!(parse_operator("").is_err());
        assert!(parse_operator(&URL_SAFE_NO_PAD.encode([0u8; 32])).is_err());
        let a = parse_operator(&URL_SAFE_NO_PAD.encode([1u8; 32])).unwrap();
        let b = parse_operator(&URL_SAFE_NO_PAD.encode([2u8; 32])).unwrap();
        assert!(!a.same_as(&b));
        assert!(a.same_as(&a));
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
