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
mod channels;

/// Compare the original wire bytes before an authenticated private handler
/// reads or modifies the global registry.
pub(crate) fn check_service_body(ctx: &WorkspaceContext, raw: &[u8]) -> Result<()> {
    if !ctx.capabilities().contains(&hex(&sha(raw))) {
        return Err(CoreError::Forbidden);
    }
    Ok(())
}

mod resolution;
pub use resolution::{DeletionChecks, DeletionReceipt, DeletionVerifier};
mod directory;
pub use directory::DeviceDirectory;
mod security;
pub(crate) mod speech;
pub(crate) use security::LocalJson;
pub use security::{
    Security, local_hosts, parse_trust_proxy, serve_public, trust_proxy_from_env,
};
mod protection;
mod provider;
pub use protection::ProtectionLog;
mod legacy;
mod limits;
mod login;
mod uploads;
use uploads::UPLOADS;
mod exchange;
mod finance;
mod proxy;
mod routes;
mod routing;
pub use legacy::NodeAccounts;
#[cfg(test)]
mod tests;
use auth::Resolved;
pub use auth::{InternalAuth, PublicAuth, job_context};
pub use provider::{ProviderClient, parse_user_service_secret, user_service_secret_from_env};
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
type Flights<T> = Mutex<HashMap<String, std::sync::Weak<tokio::sync::OnceCell<T>>>>;
#[derive(Clone, Copy)]
enum Reservation<'a> {
    Challenge(&'a PendingLogin, i64),
    AutoGrant(Uuid, &'a Upstream),
}
async fn flight<T>(flights: &Flights<T>, id: &str) -> Arc<tokio::sync::OnceCell<T>> {
    let mut table = flights.lock().await;
    table.retain(|_, v| v.strong_count() > 0);
    if let Some(cell) = table.get(id).and_then(std::sync::Weak::upgrade) {
        return cell;
    }
    let cell = Arc::new(tokio::sync::OnceCell::new());
    table.insert(id.to_owned(), Arc::downgrade(&cell));
    cell
}
pub struct Gateway {
    #[cfg(test)]
    fault: std::sync::atomic::AtomicU8,
    checking: Flights<Result<()>>,
    callbacks: Flights<Result<(bool, bool)>>,
    exchanged: Mutex<HashMap<String, login::Exchanged>>,
    store: PgStore,
    ctx: WorkspaceContext,
    network: Network,
    provider: ProviderClient,
    phone_enabled: bool,
    vault: Vault,
    core_id: String,
    origin: String,
    bindings: Bindings,
    speech: speech::Sessions,
    finance: finance::InFlight,
    security: Security,
    checked: Mutex<HashMap<String, (u64, i64, std::time::Instant)>>,
    budgets: limits::Budgets,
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
            || !bindings.protection.is_edge_writer(ctx.wid())
            || core_id.is_empty()
            || url.origin().ascii_serialization() != origin
            || !matches!(url.scheme(), "https" | "http")
            || ctx.wid() == network.primary
            || network.legacy.contains(&ctx.wid())
        {
            return Err(CoreError::Invalid);
        }
        Ok(Self {
            #[cfg(test)]
            fault: Default::default(),
            store,
            ctx,
            network,
            provider,
            phone_enabled: std::env::var("NEXBOT_ENABLE_PHONE_LOGIN").as_deref() == Ok("1"),
            vault,
            core_id: core_id.into(),
            origin: origin.into(),
            security: Security::new(origin, &[], None, None)?,
            bindings,
            speech: Default::default(),
            finance: Default::default(),
            checking: Mutex::default(),
            callbacks: Mutex::default(),
            exchanged: Mutex::default(),
            checked: Mutex::default(),
            budgets: limits::Budgets::default(),
            choices: Mutex::default(),
        })
    }
    /// Configure the single trusted proxy header and local listen addresses
    /// at startup. Without this opt-in forwarded IPs carry no authority.
    pub(crate) fn accepts_channel(
        &self,
        target: core_wire::internal::RouteTarget,
        epoch: u64,
    ) -> bool {
        use core_wire::internal::Target;
        epoch == self.network.epoch
            && match target.target {
                Target::Workspace => target.wid == self.network.primary,
                Target::Legacy => self.network.is_legacy(target.wid),
            }
    }
    pub fn ingress(
        mut self,
        local: &[String],
        proxy: Option<&str>,
        upload: Option<&str>,
    ) -> Result<Self> {
        self.security = Security::new(&self.origin, local, proxy, upload)?;
        Ok(self)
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
    async fn exchange_lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut pending = self.choices.lock().await;
        pending.retain(|_, v| v.strong_count() > 0);
        let lock = pending
            .get(id)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| Arc::new(Mutex::new(())));
        pending.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }
    async fn configuration(&self) -> Result<Provider> {
        let config = self.read().await?.provider().await?;
        if config.base != self.provider.base {
            return Err(error(503, "用户中心配置不可用"));
        }
        Ok(config)
    }
    async fn external<T>(
        &self,
        kind: &str,
        reference: &str,
        call: &Call,
        claim: Option<Reservation<'_>>,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let (id, value, fence) = self
            .send_interactive(kind, reference, call, claim, work)
            .await?;
        // A provider acknowledgement is an audit record only. It is never
        // consulted to skip business processing on a later login.
        self.store
            .register_result(
                &self.ctx,
                &fence,
                &InteractiveReceipt {
                    id: &id,
                    kind,
                    state: "done",
                    ticket: None,
                },
            )
            .await?;
        Ok(value)
    }
    async fn send_interactive<T>(
        &self,
        kind: &str,
        reference: &str,
        call: &Call,
        claim: Option<Reservation<'_>>,
        work: impl Future<Output = Result<T>>,
    ) -> Result<(String, T, core_domain::access::WriteFence)> {
        let id = Uuid::new_v4().to_string();
        let mut tx = self.write(call).await?;
        let fence = tx.fence().clone();
        let pending = match claim {
            Some(Reservation::Challenge(p, max)) => {
                tx.claim_login(p, max).await?;
                Some(p)
            }
            Some(Reservation::AutoGrant(target, upstream)) => {
                tx.reserve_auto_grant(reference, target, upstream, &self.vault)
                    .await?;
                None
            }
            None => None,
        };
        tx.begin_interactive(&id, kind, reference).await?;
        if let Err(e) = tx.commit().await {
            self.unsent(&id, pending).await?;
            return Err(e);
        }
        if let Err(e) = call.check().and_then(|_| self.fault(14)) {
            self.unsent(&id, pending).await?;
            return Err(e);
        }
        let failure = match work.await {
            Ok(value) => return Ok((id, value, fence)),
            Err(e) => e,
        };
        if matches!(
            failure,
            CoreError::Identity {
                code: Some("not_dispatched"),
                ..
            }
        ) {
            self.unsent(&id, pending).await?;
            return Err(provider::unreachable());
        }
        let state = match &failure {
            CoreError::Forbidden if matches!(claim, Some(Reservation::AutoGrant(..))) => "failed",
            CoreError::Identity {
                status: 400..=499, ..
            } => "failed",
            _ => "unknown",
        };
        let receipt = self
            .store
            .register_result(
                &self.ctx,
                &fence,
                &InteractiveReceipt {
                    id: &id,
                    kind,
                    state,
                    ticket: None,
                },
            )
            .await;
        if matches!(claim, Some(Reservation::AutoGrant(..)))
            && (state == "unknown" || receipt.is_err())
        {
            return Err(CoreError::UnknownEffect);
        }
        receipt?;
        Err(failure)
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
    login_route("/api/auth/email/continue"),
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
const fn stream(path: &'static str) -> Route {
    Route::new(path, Timeout::Stream, || any(routes::proxy)).public()
}
pub const PROXY_ROUTES: &[Route] = &[
    UPLOADS[0].route(),
    UPLOADS[1].route(),
    UPLOADS[2].route(),
    UPLOADS[3].route(),
    UPLOADS[4].route(),
    UPLOADS[5].route(),
    UPLOADS[6].route(),
    UPLOADS[7].route(),
    stream("/api/events"),
    stream("/api/cli-agents/stream"),
    stream("/api/computer/stream"),
    stream("/api/dictation/stream"),
    stream("/dcp/v1/connect"),
    Route::new("/hooks/github/{monitor}", Timeout::Normal, || {
        any(routes::proxy)
    })
    .public()
    .errors(http::errors::github),
    Route::new("/feishu/s/{*token}", Timeout::Normal, || any(routes::proxy)).public(),
    Route::new("/feishu/s/", Timeout::Normal, || any(routes::proxy)).public(),
    Route::new("/api/{*path}", Timeout::Long, || any(routes::proxy)).public(),
];
pub const INTERNAL_ROUTES: &[Route] = &[
    Route::new(CHECK, Timeout::Normal, || post(auth::check)).authenticate_only(),
    Route::new(
        core_wire::domains::identity::COLLECTOR_OWNER,
        Timeout::Normal,
        || post(auth::collector_owner),
    )
    .authenticate_only(),
    Route::new(DIRECTORY, Timeout::Normal, || post(directory::command)).authenticate_only(),
];
pub const PUBLIC_SECURITY: Option<crate::PublicSecurity> = Some(security::layer);

pub const JOBS: &[http::jobs::Job] = &[http::jobs::Job {
    name: "identity.maintenance",
    owner: http::jobs::Owner::Edge,
    schedule: http::jobs::Schedule::Every(std::time::Duration::from_secs(1)),
    stop: http::jobs::Stop::Drain(crate::http::DRAIN_TIMEOUT),
    run: |run| {
        Box::pin(async move {
            let g = run.state.service::<Arc<Gateway>>()?;
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            g.exchanged.lock().await.retain(|_, e| e.expires > now());
            let store = run.state.store()?;
            let mut tx = store.write(&run.context, &run.fence).await?;
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            let attempt = Uuid::new_v4();
            let next = tx
                .maintain_identity_until(
                    matches!(&run.phase, http::jobs::Phase::Recover),
                    &run.stop,
                    attempt,
                )
                .await?;
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            tx.commit().await?;
            if let Some((id, cipher)) = next {
                let outcome = g.revoke_pending(&id, cipher, &run.stop).await;
                store
                    .register_result(
                        &run.context,
                        &run.fence,
                        &DispatchReceipt {
                            id: &id,
                            attempt,
                            outcome,
                        },
                    )
                    .await?;
            }
            if run.stop.is_cancelled() {
                return Ok(None);
            }
            if let Ok(checks) = run.state.service::<DeletionVerifier>() {
                let call = Call {
                    cancel: run.stop.child_token(),
                    deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(3),
                };
                // A failed receipt query never holds up unrelated deliveries.
                let _ = tokio::time::timeout_at(
                    call.deadline,
                    g.check_deletion(checks.0.as_ref(), &call),
                )
                .await;
            }
            dispatch_changes(run).await
        })
    },
}];

impl Gateway {
    async fn revoke_pending(
        &self,
        id: &str,
        cipher: Option<String>,
        stop: &tokio_util::sync::CancellationToken,
    ) -> DispatchOutcome {
        if stop.is_cancelled() {
            return DispatchOutcome::RevocationNotSent;
        }
        let held = cipher.and_then(|cipher| {
            if id.starts_with("logout:") || id.starts_with("register_revoke:") {
                self.vault.open::<Upstream>(&cipher).ok().map(Some)
            } else {
                self.vault
                    .open::<Challenge>(&cipher)
                    .ok()
                    // A legacy grant may already own the upstream session.
                    // Expiring its challenge cannot prove non-delivery.
                    .map(|c| if c.legacy_grant { None } else { c.upstream })
            }
        });
        if stop.is_cancelled() {
            return DispatchOutcome::RevocationNotSent;
        }
        DispatchOutcome::Revoked(match held {
            Some(Some(s)) => Some(self.provider.revoke(&s).await.is_ok()),
            Some(None) => Some(true),
            None => {
                eprintln!("WARN: retiring unusable identity revocation");
                None
            }
        })
    }
}
async fn dispatch_changes(run: http::jobs::Run) -> Result<Option<tokio::time::Instant>> {
    let g = run.state.service::<Arc<Gateway>>()?;
    // A legacy backend hosts independent workspaces. A failed probe only
    // defers its own ordered queue, never the entire Node transport.
    let mut unavailable = Vec::new();
    let mut unavailable_logouts = Vec::new();
    let mut unavailable_holds = Vec::new();
    let mut unavailable_grants = Vec::new();
    let store = run.state.store()?;
    for _ in 0..32 {
        if run.stop.is_cancelled() {
            break;
        }
        let mut tx = store.write(&run.context, &run.fence).await?;
        if run.stop.is_cancelled() {
            break;
        }
        let attempt = Uuid::new_v4();
        let Some((change, target)) = tx
            .claim_available_change(
                &unavailable,
                &unavailable_logouts,
                &unavailable_holds,
                &unavailable_grants,
                &run.stop,
                attempt,
            )
            .await?
        else {
            break;
        };
        if run.stop.is_cancelled() {
            break;
        }
        tx.commit().await?;
        let call = Call {
            cancel: run.stop.child_token(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
        };
        let result = if run.stop.is_cancelled() {
            Err(CoreError::Busy)
        } else {
            tokio::time::timeout_at(call.deadline, g.deliver_change(&change, &call))
                .await
                .unwrap_or(Err(CoreError::Timeout))
        };
        let outcome = match result {
            Ok(()) => DispatchOutcome::Delivered,
            Err(error) => {
                let rejection = Rejection::from_error(&error);
                if rejection.is_none() {
                    let kinds: &[&str] = match change.kind.as_str() {
                        "legacy_logout" | "legacy_hold" => {
                            if let Some(wid) = target {
                                if change.kind == "legacy_hold" {
                                    unavailable_holds.push(wid);
                                    unavailable_logouts.push(wid);
                                    unavailable_grants.push(wid);
                                } else if change.id.starts_with("grant_logout:") {
                                    unavailable_grants.push(wid);
                                } else {
                                    unavailable_logouts.push(wid);
                                }
                            }
                            &[]
                        }
                        "rotation_log" => &["rotation_log"],
                        "isolate" | "deleted" => &["isolate", "deleted"],
                        _ => &["login", "revoked", "rotated", "profile"],
                    };
                    unavailable.extend_from_slice(kinds);
                }
                DispatchOutcome::Retry(rejection)
            }
        };
        store
            .register_result(
                &run.context,
                &run.fence,
                &DispatchReceipt {
                    id: &change.id,
                    attempt,
                    outcome,
                },
            )
            .await?;
    }
    Ok(None)
}
