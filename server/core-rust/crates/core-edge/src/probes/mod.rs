//! Private first-cut listener. This file is included by the G composition
//! root, never by the browser router, device directory or normal session store.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::post,
};
use core_domain::access::{WorkspaceContext, WriteFence};
use core_store::postgres::{Permit, PgStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
mod lifecycle;
mod window;
pub use window::{ProbeWindow, ReadWindow, WindowState};
#[cfg(unix)]
mod socket;
#[cfg(test)]
mod tests;
#[cfg(unix)]
pub use socket::serve;
pub mod live;
mod node;
pub mod signed;
pub use node::Node;

pub type Result<T> = std::result::Result<T, StatusCode>;
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const TTL: Duration = Duration::from_secs(60);
const MAX_WINDOW_MS: i64 = 15 * 60 * 1000;
use core_domain::site::CLOCK_TOLERANCE_MS;
pub(crate) fn deadline(cut: &Cut) -> Option<Instant> {
    deadline_at(cut, now(), Instant::now())
}
fn deadline_at(cut: &Cut, at: i64, start: Instant) -> Option<Instant> {
    let remaining = cut.probe_deadline_ms?.checked_sub(at)?;
    // Startup may wait out a small local correction. Never add the tolerance
    // to the authorized duration, even if the process starts before issuance.
    (1..=MAX_WINDOW_MS + CLOCK_TOLERANCE_MS)
        .contains(&remaining)
        .then(|| start + Duration::from_millis(remaining.min(MAX_WINDOW_MS) as u64))
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(DENIED)
}

pub struct Cut {
    pub permit: Permit,
    pub primary: Uuid,
    pub release: String,
    pub frozen: BTreeMap<Uuid, String>,
    /// Unix milliseconds from this activation permit. Missing on ordinary startup.
    pub probe_deadline_ms: Option<i64>,
}

pub struct Authority {
    pub edge: PgStore,
    pub context: WorkspaceContext,
    pub fence: WriteFence,
}
impl Authority {
    // Gateway::admit_legacy uses this same gate before dispatching both
    // reads and writes. Never issue a legacy request or acquire a write tx.
    async fn legacy_held(&self, wid: Uuid) -> Result<bool> {
        use core_store::Store;
        let mut tx = self.edge.read(&self.context).await.map_err(|_| BUSY)?;
        match tx.require_available(wid).await {
            Ok(()) => Ok(false),
            Err(core_domain::CoreError::Busy) => {
                // SQL timeouts also map to Busy, but abort this transaction.
                // A failed follow-up query or an already retired account is
                // not evidence that the gateway blocked a pending deletion.
                require(!tx.legacy_deleted(wid).await.map_err(|_| BUSY)?)?;
                Ok(true)
            }
            Err(_) => Err(BUSY),
        }
    }

    async fn check(&self, c: &Cut) -> Result<()> {
        require(
            self.context.wid() == c.permit.wid
                && self.context.cut_epoch() == c.permit.cut_epoch
                && !c.permit.revoked.is_cancelled(),
        )?;
        // Check the actual authority and lease without claiming or renewing.
        require(
            self.fence.cut_id() == c.permit.cut_id && self.fence.cut_epoch() == c.permit.cut_epoch,
        )?;
        self.edge
            .validate(&self.context, &self.fence)
            .await
            .map_err(|_| BUSY)
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Process {
    Healthy,
    Disabled,
}
#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Traffic {
    Gateway,
    Node,
    Hold,
}
#[derive(Clone, Serialize)]
pub struct Measurement {
    pub listener_pid: u32,
    pub traffic: Traffic,
    pub public_writer: Traffic,
    pub primary_writer: Traffic,
    pub node: Process,
    pub gateway: Process,
    pub workspace: Process,
    pub postgres: Process,
    pub permit_live: bool,
    pub node_tasks: u64,
    pub node_outbox: u64,
    pub node_unknown: u64,
    pub wrong_routes: u64,
    pub dual_writers: u64,
}
#[derive(Clone, Serialize)]
pub struct Resources {
    pub snapshot: String,
    pub legacy_primary_handles: u64,
    pub usage: BTreeMap<String, u64>,
    pub limits: BTreeMap<String, u64>,
}
#[derive(Serialize, Deserialize)]
pub struct Readings {
    pub sessions: u64,
    pub conversations: u64,
    pub devices: u64,
    pub online: u64,
    pub connected: u64,
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Todo {
    pub id: String,
    pub done: bool,
    pub cursor: i64,
    pub boot: Uuid,
}
#[derive(Clone)]
pub struct LegacyRoute {
    pub target: Traffic,
    pub imported: u64,
}
/// Live, typed composition ports. No generic URL, payload, account login,
/// user message or device command can cross this interface. W owns all
/// mutations and checks its own fence. A deletion returns a fresh row count.
pub trait Ports: Send + Sync + 'static {
    fn measure(&self) -> impl Future<Output = Result<Measurement>> + Send;
    fn resources(&self) -> impl Future<Output = Result<Resources>> + Send;
    fn legacy_route(&self, wid: Uuid) -> impl Future<Output = Result<LegacyRoute>> + Send;
    fn primary_status(&self) -> impl Future<Output = Result<u16>> + Send;
    fn read(&self) -> impl Future<Output = Result<Readings>> + Send;
    fn dictation_handshake(&self) -> impl Future<Output = Result<u16>> + Send;
    fn create_completed(&self, id: &str) -> impl Future<Output = Result<Todo>> + Send;
    fn sync_event(&self, receipt: &Todo) -> impl Future<Output = Result<Todo>> + Send;
    fn delete_and_count(&self, id: &str) -> impl Future<Output = Result<u64>> + Send;
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(Serialize))]
struct Input {
    version: u8,
    cut_id: Uuid,
    epoch: u64,
    cut_epoch: u64,
    #[serde(deserialize_with = "window::rollback_id")]
    rollback_id: Option<Uuid>,
    release: String,
    edge: Uuid,
    run: Uuid,
    wid: Uuid,
    step: String,
    #[serde(deserialize_with = "window::details")]
    details: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    session: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    request_id: Uuid,
    directory: String,
}

struct Run {
    step: String,
    grant: Option<Uuid>,
    expires: Instant,
    closed: bool,
    dirty: bool,
    created: bool,
    receipt: Option<Todo>,
    // A caller may time out after W accepted the remove. Keep polling that
    // same request on retry until we have its receipt or a definite failure.
    removing: Option<futures_util::future::BoxFuture<'static, Result<u64>>>,
}
impl Run {
    fn new(step: &str, until: Instant) -> Self {
        Self {
            step: step.to_owned(),
            grant: None,
            expires: (Instant::now() + TTL).min(until),
            closed: false,
            dirty: false,
            created: false,
            receipt: None,
            removing: None,
        }
    }
}
#[derive(Default)]
struct Registry {
    runs: BTreeMap<Uuid, Arc<AsyncMutex<Run>>>,
    closing: bool,
    retired: BTreeMap<Uuid, String>,
    shutdown_run: Option<Uuid>,
    acknowledged: bool,
    sweep: Option<watch::Receiver<Option<Result<()>>>>,
}

pub struct Channel<P> {
    cut: Cut,
    until: Option<Instant>,
    gate: Option<Arc<window::Gate>>,
    stop: CancellationToken,
    listener_gone: CancellationToken,
    listener_check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ports: Arc<P>,
    node: Node,
    authority: Option<Arc<Authority>>,
    lease_revoked: CancellationToken,
    registry: Mutex<Registry>,
    activity: tokio::sync::RwLock<()>,
}
impl<P: Ports> Channel<P> {
    pub fn new(cut: Cut, ports: P, node: Node, authority: Authority) -> Self {
        Self::build(cut, ports, node, Some(authority))
    }
    #[cfg(test)]
    pub fn fixture(cut: Cut, ports: P, node: Node) -> Self {
        Self::build(cut, ports, node, None)
    }
    fn build(cut: Cut, ports: P, node: Node, authority: Option<Authority>) -> Self {
        Self {
            until: deadline(&cut),
            gate: None,
            stop: CancellationToken::new(),
            listener_gone: CancellationToken::new(),
            listener_check: None,
            cut,
            ports: Arc::new(ports),
            node,
            lease_revoked: authority
                .as_ref()
                .map(|a| a.edge.revoked())
                .unwrap_or_default(),
            authority: authority.map(Arc::new),
            registry: Mutex::default(),
            activity: tokio::sync::RwLock::new(()),
        }
    }
    fn active(&self) -> bool {
        !self.stop.is_cancelled() && self.permitted()
    }
    fn permitted(&self) -> bool {
        // Also observe a matching durable Closed at the deadline. This
        // cannot admit an operation after either of the two clocks expires.
        self.window() != WindowState::Closed
            && self.listener_check.as_ref().is_none_or(|current| current())
            && !self.cut.permit.revoked.is_cancelled()
            && !self.lease_revoked.is_cancelled()
            && self.until.is_some_and(|t| Instant::now() < t)
            && self.cut.probe_deadline_ms.is_some_and(|at| now() < at)
    }
    async fn authorize(&self) -> Result<()> {
        require(self.active())?;
        self.check_permit().await?;
        require(self.active())
    }
    async fn check_permit(&self) -> Result<()> {
        require(self.permitted())?;
        match &self.authority {
            Some(auth) => auth.check(&self.cut).await,
            #[cfg(test)]
            None => Ok(()),
            #[cfg(not(test))]
            None => Err(DENIED),
        }?;
        require(self.permitted())
    }
    async fn check_legacy(&self, input: &Input, quarantined: bool) -> Result<Value> {
        let legacy: Legacy = serde_json::from_value(input.details.clone()).map_err(|_| DENIED)?;
        let directory = self.cut.frozen.get(&input.wid).ok_or(DENIED)?;
        require(
            input.wid != self.cut.primary
                && input.wid != self.cut.permit.wid
                && directory == &legacy.directory
                && !legacy.request_id.is_nil(),
        )?;
        if quarantined {
            let authority = self.authority.as_ref().ok_or(DENIED)?;
            let read_denied = authority.legacy_held(input.wid).await?;
            let write_denied = authority.legacy_held(input.wid).await?;
            self.authorize().await?;
            require(read_denied && write_denied && self.active())?;
            return Ok(
                json!({"request_id": legacy.request_id, "directory": directory,
                "read_denied":read_denied,"write_denied":write_denied}),
            );
        }
        let route = self.ports.legacy_route(input.wid).await?;
        require(route.target == Traffic::Node)?;
        self.node
            .verify(input.wid, self.cut.permit.cut_epoch, legacy.request_id)
            .await?;
        Ok(
            json!({"request_id":legacy.request_id,"origin":"node","healthy":true,"authenticated":false,
            "status":401,"imported":route.imported}),
        )
    }
    async fn handle(self: &Arc<Self>, op: &str, j: &Input) -> Result<Value> {
        let c = &self.cut;
        require(
            j.version == 2
                && j.rollback_id.is_none()
                && j.cut_id == c.permit.cut_id
                && !j.cut_id.is_nil()
                && j.epoch == j.cut_epoch
                && j.epoch == c.permit.cut_epoch
                && j.epoch > 0
                && !j.run.is_nil()
                && j.edge == c.permit.wid
                && j.wid != j.edge
                && !j.wid.is_nil()
                && j.release == c.release
                && !j.step.is_empty(),
        )?;
        self.authorize().await?;
        if op == "shutdown" {
            return self.shutdown(j).await;
        }
        require(matches!(
            j.step.as_str(),
            "start_public"
                | "import_primary"
                | "analyze_primary"
                | "activate_primary"
                | "start_primary"
                | "observe"
        ))?;
        // A waiting request must pass admission again after the drain
        // barrier. Only an existing run can be cleaned while closing.
        require(op == "close" || !self.closing()?)?;
        let _active = self.activity.read().await;
        require(self.active() && (op == "close" || !self.closing()?))?;
        if matches!(op, "legacy" | "quarantined") {
            return self.check_legacy(j, op == "quarantined").await;
        }
        require(j.wid == c.primary)?;
        if op == "close" {
            require(j.details == json!({}))?;
        }
        let Some(entry) = self.run(j.run, &j.step, op == "close")? else {
            // Already removed by the successful part of a shutdown sweep.
            return Ok(json!({"sealed":true,"remaining_rows":0,"live_sessions":0}));
        };
        let mut run = entry.lock().await;
        require(run.step == j.step && self.active())?;
        if op == "close" {
            self.close(j.run, &mut run).await?;
            if self.closing()? {
                self.forget(j.run, &entry, &run.step)?;
            }
            return Ok(
                json!({"sealed":run.closed,"remaining_rows":u8::from(run.dirty),"live_sessions":u8::from(run.grant.is_some())}),
            );
        }
        require(!run.closed && run.expires > Instant::now() && !self.closing()?)?;
        if j.details == json!({}) {
            return match op {
                "measure" => Ok(json!(self.ports.measure().await?)),
                "resources" => Ok(json!(self.ports.resources().await?)),
                "primary-status" => Ok(json!(self.ports.primary_status().await?)),
                "open"
                    if run.grant.is_none()
                        && matches!(j.step.as_str(), "start_primary" | "observe") =>
                {
                    require(self.ports.primary_status().await? == 200)?;
                    require(self.active() && !self.closing()? && run.expires > Instant::now())?;
                    let id = Uuid::new_v4();
                    run.grant = Some(id);
                    Ok(
                        json!({"session":id,"expires_ms":now()+run.expires.saturating_duration_since(Instant::now()).as_millis() as i64}),
                    )
                }
                _ => Err(DENIED),
            };
        }
        let s: Session = serde_json::from_value(j.details.clone()).map_err(|_| DENIED)?;
        require(run.grant == Some(s.session))?;
        let id = marker(c.permit.cut_id, j.run);
        match op {
            "read" => Ok(json!(self.ports.read().await?)),
            "dictation" => Ok(json!(self.ports.dictation_handshake().await?)),
            "todo-create" if j.step == "observe" && !run.created => {
                run.created = true;
                run.dirty = true;
                let receipt = self.ports.create_completed(&id).await?;
                require(
                    receipt.id == id
                        && receipt.done
                        && receipt.cursor > 0
                        && !receipt.boot.is_nil(),
                )?;
                run.receipt = Some(receipt.clone());
                Ok(json!(receipt))
            }
            "events" if run.dirty && run.removing.is_none() => {
                let receipt = run.receipt.as_ref().ok_or(DENIED)?;
                let event = self.ports.sync_event(receipt).await?;
                require(&event == receipt)?;
                Ok(json!(event))
            }
            "todo-delete" if run.dirty => {
                self.remove(j.run, &mut run).await?;
                Ok(json!({"id":id,"remaining_rows":0}))
            }
            _ => Err(DENIED),
        }
    }
    fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/v1/probes/{op}", post(dispatch::<P>))
            .layer(DefaultBodyLimit::max(16 * 1024))
            .with_state(self)
    }
    #[cfg(test)]
    pub fn fixture_router(self: Arc<Self>) -> Router {
        self.router()
    }
}
use core_store::postgres::probe_todos::marker;
async fn dispatch<P: Ports>(
    State(state): State<Arc<Channel<P>>>,
    Path(op): Path<String>,
    Json(j): Json<Input>,
) -> Result<Json<Value>> {
    let until = state.until.ok_or(DENIED)?;
    let data = tokio::select! {
        biased;
        _ = state.listener_gone.cancelled() => return Err(DENIED),
        _ = state.cut.permit.revoked.cancelled() => return Err(DENIED),
        _ = state.lease_revoked.cancelled() => return Err(DENIED),
        _ = tokio::time::sleep_until(until) => return Err(DENIED),
        result = timeout(Duration::from_secs(3), live::RUN.scope(j.run, state.handle(&op, &j))) => result.map_err(|_| BUSY)??,
    };
    require(state.permitted() && (op == "shutdown" || !state.stop.is_cancelled()))?;
    let observed_ms = now();
    let response = Json(
        json!({"cut_id":j.cut_id,"epoch":j.epoch,"wid":j.wid,"run":j.run,"release":j.release,"observed_ms":observed_ms,"data":data}),
    );
    // No cancellation point between accepting the receipt and handing
    // the response to axum. The listener still drains this connection.
    if op == "shutdown" {
        let mut registry = state.registry.lock().map_err(|_| BUSY)?;
        if let Some(gate) = &state.gate {
            require(
                registry.shutdown_run == Some(j.run)
                    && (gate.binding.issued_ms..gate.binding.probe_deadline_ms)
                        .contains(&observed_ms)
                    && state.active(),
            )?;
        }
        registry.acknowledged = true;
        #[cfg(test)]
        if state.gate.is_none() {
            state.stop.cancel();
        }
    }
    Ok(response)
}
