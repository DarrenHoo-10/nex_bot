//! One process-local gate for a Stock-managed shared application. No SQL
//! transaction or state mutex lives across a request to W, Stock or Feishu.
use super::*;
use crate::domains::finance::FinanceEdge;
use core_domain::{
    access::{WorkspaceContext, WriteFence},
    domains::finance::{not_sent, number, version_conflict},
    legacy_digest::hash,
};
use core_store::postgres::PgStore;
use std::sync::{Mutex, OnceLock, Weak};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use tokio_util::sync::CancellationToken;

pub(crate) struct SharedGate {
    shared: Arc<Shared>,
    finance: Arc<FinanceEdge>,
    store: PgStore,
    ctx: WorkspaceContext,
    app: String,
    actions: Arc<RwLock<()>>,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    socket: Weak<Generation>,
    observed: Option<(i64, String)>,
    draining: bool,
}
struct Generation {
    id: Uuid,
    stop: CancellationToken,
    snapshot: OnceLock<Snapshot>,
    initial: OnceLock<ChannelReady>,
}
#[derive(PartialEq, Eq)]
struct Snapshot {
    version: i64,
    writer: WriteFence,
    account: Account,
    binding: String,
    credential: String,
    handoff: i64,
}
pub(super) struct Lease {
    gate: Arc<SharedGate>,
    generation: Arc<Generation>,
    socket: bool,
    _active: OwnedRwLockReadGuard<()>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if self.socket {
            self.generation.stop.cancel();
        }
    }
}
struct Draining<'a>(&'a SharedGate);
impl Drop for Draining<'_> {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .draining = false;
    }
}
#[derive(Clone, Copy)]
pub(super) enum Phase {
    Start,
    Reserved,
    Connected,
}

async fn limited<T>(call: &Call, work: impl Future<Output = Result<T>>) -> Result<T> {
    call.check()?;
    tokio::select! {biased;
        _=call.cancel.cancelled()=>Err(CoreError::Busy),
        _=tokio::time::sleep_until(call.deadline)=>Err(CoreError::Timeout),
        r=work=>{call.check()?;r}
    }
}

impl SharedGate {
    pub(crate) fn new(
        state: &AppState,
        shared: Arc<Shared>,
        finance: Arc<FinanceEdge>,
    ) -> Result<Self> {
        let app = shared.app.clone().ok_or(CoreError::MissingService)?;
        if shared.primary != finance.primary
            || !shared.managed
            || finance.stock.managed.as_ref() != Some(&app)
        {
            return Err(CoreError::Forbidden);
        }
        shared.guard(&app)?;
        Ok(Self {
            app,
            shared,
            finance,
            store: state.store()?.clone(),
            ctx: state.service::<jobs::Authorization>()?.0.clone(),
            actions: Default::default(),
            state: Default::default(),
        })
    }

    fn invalidate(&self) {
        if let Some(g) = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .socket
            .upgrade()
        {
            g.stop.cancel();
        }
    }
    fn observe(&self, v: &Value) -> Result<i64> {
        let version = number(&v["version"]).ok_or(CoreError::Forbidden)?;
        let owner = v["owner"]
            .as_str()
            .filter(|v| matches!(*v, "core" | "stock" | "paused"))
            .ok_or(CoreError::Forbidden)?;
        if v["managed"] != true || v["appId"] != self.app {
            return Err(CoreError::Forbidden);
        }
        let mut state = self.state.lock().map_err(|_| CoreError::Internal)?;
        if let Some((last, prev)) = &state.observed
            && (version < *last || version == *last && prev != owner)
        {
            return Err(CoreError::Conflict);
        }
        if let Some(g) = state.socket.upgrade()
            && (owner != "core" || g.snapshot.get().is_some_and(|s| s.version != version))
        {
            g.stop.cancel();
        }
        state.observed = Some((version, owner.to_owned()));
        Ok(version)
    }
    pub(crate) async fn ownership(&self, app: &str, call: &Call) -> Result<Value> {
        if self.app != app {
            return Err(CoreError::Forbidden);
        }
        let result = limited(call, async {
            let v = self.finance.managed_channel(app).await?;
            self.observe(&v)?;
            Ok(v)
        })
        .await;
        if result.is_err() {
            self.invalidate();
        }
        result
    }

    // try_read also prevents a callback racing a queued transfer from
    // waiting for the writer that is waiting for this very socket.
    async fn acquire(self: &Arc<Self>, app: &str, id: Option<Uuid>, call: &Call) -> Result<Lease> {
        if self.app != app {
            return Err(CoreError::Forbidden);
        }
        let active = self
            .actions
            .clone()
            .try_read_owned()
            .map_err(|_| CoreError::Busy)?;
        let generation = {
            let mut state = self.state.lock().map_err(|_| CoreError::Internal)?;
            if state.draining {
                return Err(CoreError::Busy);
            }
            match (id, state.socket.upgrade()) {
                (Some(id), None) if !id.is_nil() => {
                    let next = Arc::new(Generation {
                        id,
                        stop: self.shared.guard(app)?.revoked.child_token(),
                        snapshot: OnceLock::new(),
                        initial: OnceLock::new(),
                    });
                    state.socket = Arc::downgrade(&next);
                    next
                }
                (None, Some(g)) if g.snapshot.get().is_some() => g,
                _ => return Err(CoreError::Busy),
            }
        };
        let lease = Lease {
            gate: self.clone(),
            generation,
            socket: id.is_some(),
            _active: active,
        };
        lease
            .check(
                if id.is_some() {
                    Phase::Start
                } else {
                    Phase::Connected
                },
                call,
            )
            .await?;
        Ok(lease)
    }

    async fn primary(&self) -> Result<Account> {
        let target = self.shared.link(self.shared.primary)?.target;
        if target.target != Target::Workspace || !self.shared.authority.authorized(target).await? {
            return Err(CoreError::Forbidden);
        }
        self.store
            .read(&self.ctx)
            .await?
            .feishu_account(self.shared.primary)
            .await
    }

    async fn confirm_stop(&self, fence: &WriteFence, call: &Call) -> Result<ChannelSource> {
        let (source, credentials) = {
            let mut read = self.store.read(&self.ctx).await?;
            (
                read.feishu_channel_source(&self.app).await?,
                read.channel_credentials(&self.app, &self.shared.cipher)
                    .await?,
            )
        };
        if source
            .epoch
            .is_some_and(|epoch| epoch >= fence.epoch() as i64)
        {
            return Err(CoreError::Busy);
        }
        credentials.authenticate().await?.confirm_zero().await?;
        call.check()?;
        if let (Some(previous), Some(epoch)) = (source.generation, source.epoch) {
            let mut tx = self.store.write(&self.ctx, fence).await?;
            if tx.feishu_channel_source(&self.app).await? != source {
                return Err(CoreError::Conflict);
            }
            tx.retire_fenced_feishu_socket(&self.app, previous, epoch)
                .await?;
            tx.commit().await?;
        }
        let mut read = self.store.read(&self.ctx).await?;
        let closed = read.feishu_channel_source(&self.app).await?;
        if source.credential_stamp != closed.credential_stamp
            || source.connector != closed.connector
            || source.bot != closed.bot
            || source.open_id != closed.open_id
            || !read.feishu_channel_closed(&self.app).await?
        {
            return Err(CoreError::Busy);
        }
        Ok(closed)
    }

    /// W already holds its channel mutex and has committed the pending
    /// operation. Never ask W to become ready while draining that operation.
    pub(crate) async fn transfer(
        &self,
        app: &str,
        expected: i64,
        owner: &str,
        call: &Call,
    ) -> Result<Value> {
        if app != self.app || !matches!(owner, "core" | "paused" | "stock") || expected < 0 {
            return Err(not_sent(CoreError::Invalid));
        }
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| not_sent(CoreError::Internal))?;
            if state.draining {
                return Err(not_sent(CoreError::Busy));
            }
            state.draining = true;
            if let Some(g) = state.socket.upgrade() {
                g.stop.cancel();
            }
        }
        let _draining = Draining(self);
        let _exclusive = limited(call, async {
            let fence = self.ctx.claim(&self.store, call).await?;
            let hold = self.shared.guard(app)?;
            let account = self.primary().await?;
            let exclusive = self.actions.write().await;
            let closed = self.confirm_stop(&fence, call).await?;
            let actual = self.ownership(app, call).await?;
            if actual["version"] != expected {
                return Err(version_conflict());
            }
            if hold.revoked.is_cancelled()
                || self
                    .store
                    .read(&self.ctx)
                    .await?
                    .feishu_channel_source(&self.app)
                    .await?
                    != closed
                || self.shared.guard(app)?.disconnected != hold.disconnected
                || self.primary().await? != account
            {
                return Err(CoreError::Forbidden);
            }
            self.store.validate(&self.ctx, &fence).await?;
            if hold.revoked.is_cancelled() || self.store.revoked().is_cancelled() {
                return Err(CoreError::StaleFence);
            }
            // An independent signed ownership query could have observed a
            // later version while the writer and app were being rechecked.
            if self
                .state
                .lock()
                .map_err(|_| CoreError::Internal)?
                .observed
                .as_ref()
                .map(|p| p.0)
                != Some(expected)
            {
                return Err(version_conflict());
            }
            Ok(exclusive)
        })
        .await
        .map_err(|e| {
            if matches!(
                e,
                CoreError::Identity {
                    code: Some(core_domain::domains::finance::VERSION_CONFLICT),
                    ..
                }
            ) {
                e
            } else {
                not_sent(e)
            }
        })?;
        call.check().map_err(not_sent)?;
        // Once polled, a timeout is not non-delivery. W owns reconciliation.
        let outcome = limited(call, self.finance.send_channel_change(app, expected, owner)).await?;
        self.observe(&outcome)?;
        Ok(outcome)
    }
}

impl Lease {
    pub(super) fn delivery(&self, d: &Delivery) -> Result<ManagedDelivery> {
        self.live()?;
        let scope = self
            .generation
            .initial
            .get()
            .ok_or(CoreError::Forbidden)?
            .clone();
        let binding = self
            .generation
            .snapshot
            .get()
            .ok_or(CoreError::Forbidden)?
            .binding
            .clone();
        Ok(ManagedDelivery {
            scope,
            binding,
            delivery: d.clone(),
        })
    }
    pub(super) fn matches(&self, generation: Uuid) -> bool {
        self.generation.id == generation
    }
    pub(super) fn live(&self) -> Result<()> {
        if self.generation.stop.is_cancelled() || self.gate.store.revoked().is_cancelled() {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    pub(super) fn protect(&self, tx: &mut core_store::postgres::PgWrite) {
        let stop = self.stop();
        tx.check_before_commit(Arc::new(move || {
            if stop.is_cancelled() {
                Err(CoreError::StaleFence)
            } else {
                Ok(())
            }
        }));
    }
    pub(super) fn stop(&self) -> CancellationToken {
        self.generation.stop.clone()
    }
    pub(super) async fn check(&self, phase: Phase, call: &Call) -> Result<()> {
        self.live()?;
        let g = &self.gate;
        let current = limited(call, async {
            let fence = g.ctx.claim(&g.store, call).await?;
            let guard = g.shared.guard(&g.app)?;
            let account = g.primary().await?;
            let source = g
                .store
                .read(&g.ctx)
                .await?
                .feishu_channel_source(&g.app)
                .await?;
            let source = if matches!(phase, Phase::Start) && source.generation.is_some() {
                g.confirm_stop(&fence, call).await?
            } else {
                source
            };
            if !matches!(phase, Phase::Start)
                && (source.generation != Some(self.generation.id)
                    || source.epoch != Some(fence.epoch() as i64)
                    || source.connected != matches!(phase, Phase::Connected))
            {
                return Err(CoreError::StaleFence);
            }
            let owner = g.ownership(&g.app, call).await?;
            if owner["owner"] != "core" {
                return Err(CoreError::Forbidden);
            }
            let version = number(&owner["version"]).ok_or(CoreError::Forbidden)?;
            self.live()?;
            let q = ChannelReady {
                app: g.app.clone(),
                connector: source.connector.clone(),
                bot: source.bot.clone(),
                open_id: source.open_id.clone(),
                instance: g.finance.stock.instance.clone(),
                core: g.finance.stock.core.clone(),
                identity: hash(&json!([account.issuer, account.subject]).to_string()),
                generation: self.generation.id,
                version,
                challenge: Uuid::new_v4(),
            };
            let binding = g.shared.link(g.shared.primary)?.channel_ready(&q).await?;
            g.store.validate(&g.ctx, &fence).await?;
            if g.primary().await? != account
                || guard.revoked.is_cancelled()
                || g.store
                    .read(&g.ctx)
                    .await?
                    .feishu_channel_source(&g.app)
                    .await?
                    != source
            {
                return Err(CoreError::StaleFence);
            }
            let stamp = Snapshot {
                version,
                writer: fence,
                account,
                binding,
                credential: source.credential_stamp,
                handoff: guard.disconnected,
            };
            let state = g.state.lock().map_err(|_| CoreError::Internal)?;
            if state.draining
                || !matches!(&state.observed,Some((v,owner)) if *v==version && owner=="core")
            {
                return Err(CoreError::StaleFence);
            }
            if let Some(original) = self.generation.snapshot.get() {
                if original != &stamp {
                    return Err(CoreError::StaleFence);
                }
            } else {
                self.generation
                    .initial
                    .set(q)
                    .map_err(|_| CoreError::Conflict)?;
                self.generation
                    .snapshot
                    .set(stamp)
                    .map_err(|_| CoreError::Conflict)?;
            }
            self.live()
        });
        let result = tokio::select! {biased;
            _=self.generation.stop.cancelled()=>Err(CoreError::StaleFence),
            r=current=>r
        };
        if result.is_err() {
            self.generation.stop.cancel();
        }
        result
    }
}

pub(crate) fn configured(state: &AppState, app: &str) -> Result<Option<Arc<SharedGate>>> {
    let gate = state.optional_service::<SharedGate>();
    if let Some(g) = gate {
        if g.app != app {
            return Err(CoreError::Forbidden);
        }
        return Ok(Some(g));
    }
    if state
        .optional_service::<FinanceEdge>()
        .is_some_and(|f| f.stock.managed.as_deref() == Some(app))
        && state
            .optional_service::<Arc<Shared>>()
            .is_some_and(|s| s.app.as_deref() == Some(app))
    {
        return Err(CoreError::MissingService);
    }
    Ok(None)
}
pub(super) async fn enter(
    state: &AppState,
    app: &str,
    target: RouteTarget,
    id: Option<Uuid>,
    call: &Call,
) -> Result<Option<Lease>> {
    let Some(g) = configured(state, app)? else {
        return Ok(None);
    };
    if target.target != Target::Workspace || target.wid != g.shared.primary {
        return Err(CoreError::Forbidden);
    }
    g.acquire(app, id, call).await.map(Some)
}
