//! D02. Install one Gateway as a service in both G states. The two
//! authenticators are intentionally different types.
use crate::http::{self, ApiError, Csrf, RequestId, Required, Route, Timeout};
use axum::{
    extract::{Request, State},
    http::header,
    response::Response,
    routing::{any, get, post},
};
use core_domain::{CoreError, Result, access::WorkspaceContext, domains::identity::*, ports::Call};
use core_store::{
    Store, WriteTx,
    domains::identity::*,
    postgres::{PgRead, PgStore, PgWrite},
};
use core_wire::{
    domains::identity::{CHECK, Challenge, Login, Upstream},
    public::LegacyResponse,
};
use serde_json::{Value, json};
use std::{collections::HashMap, net::IpAddr, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;
mod auth;
mod security;
pub(crate) use security::LocalJson;
pub use security::Security;
mod protection;
mod provider;
pub use protection::ProtectionLog;
mod legacy;
mod login;
mod proxy;
mod routes;
mod routing;
pub use legacy::NodeAccounts;
#[cfg(test)]
mod tests;
use auth::Resolved;
pub use auth::{InternalAuth, PublicAuth, job_context};
pub use provider::ProviderClient;
pub use proxy::{Backend, Endpoint, Network};

type ResultResponse = std::result::Result<Response, ApiError>;
fn reply(status: u16, body: impl serde::Serialize) -> Response {
    let mut response = http::legacy(LegacyResponse { status, body });
    response.extensions_mut().insert(LocalJson);
    response
}
#[derive(Clone, Copy, Default)]
pub struct Peer {
    /// Set by the trusted listener or the ingress security layer. Never
    /// derive loopback privileges from a forwarded address or Host.
    pub ip: Option<IpAddr>,
    pub loopback: bool,
    pub private: bool,
}
#[derive(Clone, Copy)]
struct ClientRequest<'a> {
    ip: Option<IpAddr>,
    origin: &'a str,
}
pub struct Bindings {
    pub devices: Arc<dyn Devices>,
    pub legacy: Arc<dyn LegacyAccounts>,
    pub protection: ProtectionLog,
    pub index_key: Key,
    pub events: Arc<dyn IdentityChanges>,
}
pub struct Gateway {
    store: PgStore,
    ctx: WorkspaceContext,
    network: Network,
    provider: ProviderClient,
    vault: Vault,
    core_id: String,
    origin: String,
    bindings: Bindings,
    security: Security,
    checked: Mutex<HashMap<String, (u64, i64, std::time::Instant)>>,
    budgets: Mutex<HashMap<String, (i64, usize)>>,
    choices: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
}
impl Gateway {
    pub fn new(
        store: PgStore,
        ctx: WorkspaceContext,
        network: Network,
        provider: ProviderClient,
        vault: Vault,
        public: (&str, &str),
        bindings: Bindings,
    ) -> Result<Self> {
        let (core_id, origin) = public;
        let url = url::Url::parse(origin).map_err(|_| CoreError::Invalid)?;
        if !matches!(ctx.principal(), core_domain::access::Principal::Job(_))
            || core_id.is_empty()
            || url.origin().ascii_serialization() != origin
            || !matches!(url.scheme(), "https" | "http")
            || ctx.wid() == network.primary
            || network.legacy.contains(&ctx.wid())
        {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            store,
            ctx,
            network,
            provider,
            vault,
            core_id: core_id.into(),
            origin: origin.into(),
            security: Security::new(origin, &[], None, None)?,
            bindings,
            checked: Mutex::default(),
            budgets: Mutex::default(),
            choices: Mutex::default(),
        })
    }
    pub fn install(
        self: Arc<Self>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> (http::AppState, http::AppState) {
        let make = |auth: Arc<dyn http::RequestAuth>| {
            http::AppState::new(
                shutdown.clone(),
                http::Config {
                    core_id: self.core_id.clone().into(),
                    now: std::time::SystemTime::now,
                },
                self.store.clone(),
                auth,
            )
            .with_service(self.clone())
            .with_service(self.security.clone())
            .with_service(http::jobs::Authorization(self.ctx.clone()))
        };
        (
            make(Arc::new(PublicAuth(self.clone()))),
            make(Arc::new(InternalAuth(self.clone()))),
        )
    }
    async fn configuration(&self) -> Result<Provider> {
        let config = self.read().await?.provider().await?;
        if config.base != self.provider.base {
            return Err(error(503, "用户中心配置不可用"));
        }
        Ok(config)
    }
    async fn budget(&self, key: String, limit: usize, message: &'static str) -> Result<()> {
        let mut map = self.budgets.lock().await;
        let at = now();
        map.retain(|_, (t, _)| at - *t <= 60_000);
        if map.len() >= 4000 && !map.contains_key(&key) {
            return Err(error(429, message));
        }
        let entry = map.entry(key).or_insert((at, 0));
        if entry.1 >= limit {
            return Err(error(429, message));
        }
        entry.1 += 1;
        Ok(())
    }
    // The edge principal has no privileges on business outboxes. Mark the
    // operation sending before I/O. A cancelled future is recovered as unknown.
    async fn external<T>(
        &self,
        kind: &str,
        reference: &str,
        call: &Call,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let id = Uuid::new_v4().to_string();
        let mut tx = self.write(call).await?;
        tx.start_identity_effect(&id, kind, reference).await?;
        tx.commit().await?;
        let result = work.await;
        let state = match &result {
            Ok(_) => "done",
            Err(CoreError::Identity {
                status: 400..=499, ..
            }) => "failed",
            Err(_) => "unknown",
        };
        let mut tx = self.write(call).await?;
        tx.finish_identity_effect(&id, state).await?;
        tx.commit().await?;
        result
    }
}

const fn post_route(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || post(routes::handle)).public()
}
const fn get_route(path: &'static str) -> Route {
    Route::new(path, Timeout::Normal, || get(routes::handle)).public()
}
const fn login_route(path: &'static str) -> Route {
    post_route(path).csrf(Csrf::Json("Invalid login request"))
}
const fn account(path: &'static str) -> Route {
    post_route(path).csrf(Csrf::Json("无效的账号请求"))
}
pub const ROUTES: &[Route] = &[
    get_route("/api/client/identity"),
    get_route("/api/auth/status"),
    get_route("/api/auth/callback"),
    login_route("/api/auth/start"),
    login_route("/api/auth/respond"),
    login_route("/api/auth/poll"),
    login_route("/api/auth/register"),
    login_route("/api/auth/register/code"),
    login_route("/api/auth/refresh"),
    login_route("/api/auth/logout"),
    post_route("/api/client/logout"),
    post_route("/api/client/login"),
    post_route("/api/session"),
    get_route("/api/clients"),
    post_route("/api/clients/invite"),
    post_route("/api/clients/revoke"),
    get_route("/api/user/profile"),
    post_route("/api/user/nickname"),
    post_route("/api/user/avatar"),
    account("/api/account/methods"),
    account("/api/account/link/start"),
    account("/api/account/link/poll"),
    account("/api/account/link/confirm"),
    post_route("/api/account/delete").csrf(Csrf::Json("Invalid request")),
];
// Per-request authorization is inside the handler because the directory
// distinguishes W from N and /api/session takes its credential from JSON.
const fn upload(path: &'static str, limit: usize) -> Route {
    Route::new(path, Timeout::Upload, || any(routes::proxy))
        .public()
        .body_limit(limit)
}
const fn stream(path: &'static str) -> Route {
    Route::new(path, Timeout::Stream, || any(routes::proxy)).public()
}
pub const PROXY_ROUTES: &[Route] = &[
    upload("/api/attachments/archive", 8_390_656),
    upload("/api/attachments", 36_000_000),
    upload("/api/groups/upload", 36_000_000),
    upload("/api/feishu/stickers/import", 36_000_000),
    upload("/api/feishu/stickers/create", 15_000_000),
    upload("/api/bots/avatars", 15_000_000),
    upload("/api/cli-agents/attach", 8_388_608),
    upload("/api/cli-agents/images", 26_214_400),
    stream("/api/events"),
    stream("/api/cli-agents/stream"),
    stream("/api/computer/stream"),
    stream("/api/dictation/stream"),
    stream("/dcp/v1/connect"),
    Route::new("/hooks/github/{monitor}", Timeout::Normal, || {
        any(routes::proxy)
    })
    .public(),
    Route::new("/feishu/s/{token}", Timeout::Normal, || any(routes::proxy)).public(),
    Route::new("/api/{*path}", Timeout::Long, || any(routes::proxy)).public(),
];
pub const INTERNAL_ROUTES: &[Route] =
    &[Route::new(CHECK, Timeout::Normal, || post(auth::check)).authenticate_only()];
pub const PUBLIC_SECURITY: Option<crate::PublicSecurity> = Some(security::layer);

pub const JOBS: &[http::jobs::Job] = &[http::jobs::Job {
    name: "identity.maintenance",
    owner: http::jobs::Owner::Edge,
    schedule: http::jobs::Schedule::Every(std::time::Duration::from_secs(1)),
    stop: http::jobs::Stop::Cancel,
    run: |run| {
        Box::pin(async move {
            let g = run.state.service::<Arc<Gateway>>()?;
            let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
            let next = tx
                .maintain_identity(matches!(&run.phase, http::jobs::Phase::Recover))
                .await?;
            tx.commit().await?;
            if let Some((id, cipher)) = next {
                let held = if id.starts_with("logout:") {
                    Some(g.vault.open::<Upstream>(&cipher)?)
                } else {
                    g.vault.open::<Challenge>(&cipher)?.upstream
                };
                let result = match held {
                    Some(s) => g.provider.revoke(&s).await,
                    None => Ok(()),
                };
                let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
                if result.is_ok() {
                    tx.finish_revoke(&id).await?
                } else {
                    tx.finish_identity_effect(&id, "unknown").await?
                }
                tx.commit().await?;
            }
            dispatch_changes(run).await
        })
    },
}];

async fn dispatch_changes(run: http::jobs::Run) -> Result<Option<tokio::time::Instant>> {
    let g = run.state.service::<Arc<Gateway>>()?;
    for _ in 0..32 {
        let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
        let Some(change) = tx.claim_identity_change().await? else {
            break;
        };
        tx.commit().await?;
        let call = Call {
            cancel: run.stop.child_token(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        };
        let result =
            tokio::time::timeout_at(call.deadline, g.bindings.events.deliver(&change, &call)).await;
        let mut tx = run.state.store()?.write(&run.context, &run.fence).await?;
        tx.finish_identity_effect(
            &change.id,
            if matches!(result, Ok(Ok(()))) {
                "done"
            } else {
                "unknown"
            },
        )
        .await?;
        tx.commit().await?;
    }
    Ok(None)
}
