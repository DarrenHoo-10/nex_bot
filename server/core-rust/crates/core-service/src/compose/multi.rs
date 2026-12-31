//! Shared W listener. Only lifecycle changes serialize. No registry lock is
//! held while assembling an application, serving a request or draining a slot.
use super::*;
use axum::{Router, http::StatusCode};
use futures_util::future::{BoxFuture, join_all};
use tokio::{
    net::TcpListener,
    sync::{Mutex, RwLock, mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};

mod config;
mod dispatch;
pub(crate) mod memory_admin;
#[cfg(test)]
mod tests;
mod transport;

const START_LIMIT: Duration = Duration::from_secs(60);
const STOP_LIMIT: Duration = Duration::from_secs(18);
const STARTUP_RETRY_WINDOW: Duration = Duration::from_secs(60);
const STARTUP_INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const STARTUP_MAX_BACKOFF: Duration = Duration::from_secs(15);
type Server = BoxFuture<'static, io::Result<()>>;
type ControlResult = std::result::Result<(), StatusCode>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallError {
    Retryable(StatusCode),
    Permanent(StatusCode),
}

impl InstallError {
    fn status(self) -> StatusCode {
        match self {
            Self::Retryable(status) | Self::Permanent(status) => status,
        }
    }

    fn retryable(self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

struct LifecycleState {
    state_file: Option<StateStore>,
    deactivated: std::collections::HashSet<Uuid>,
}

trait Factory: Send + Sync {
    fn provision(&self, _entry: config::Entry) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }

    fn prepare(
        &self,
        entry: config::Entry,
        revoked: CancellationToken,
        shutdown: CancellationToken,
    ) -> BoxFuture<'_, Result<Application>>;

    fn run(&self, state: Arc<http::AppState>, server: Server) -> Server {
        Box::pin(async move {
            verify_services(&state)?;
            Application::run(&state, async { Ok(()) }, server).await
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct WorkspaceSlot {
    wid: Uuid,
    epoch: u64,
    router: Router,
    state: Arc<http::AppState>,
    // One sender per in-flight request, response body or upgraded socket.
    drain: mpsc::WeakSender<()>,
    supervisor: JoinSet<io::Result<()>>,
}

impl WorkspaceSlot {
    fn ready(&self) -> bool {
        !self.state.shutdown.is_cancelled() && self.drain.strong_count() != 0
    }

    async fn stop(self, allow_failed: bool) -> ControlResult {
        self.state.shutdown.cancel();
        let mut task = self.supervisor;
        match timeout(STOP_LIMIT, task.join_next()).await {
            Ok(Some(Ok(Ok(())))) => Ok(()),
            Ok(Some(Ok(Err(_)))) | Ok(None) if allow_failed => {
                eprintln!("WARN: W {} cleared previously failed supervisor", self.wid);
                Ok(())
            }
            result => {
                if result.is_err() {
                    task.shutdown().await;
                }
                eprintln!("WARN: W {} supervisor failed to drain", self.wid);
                Err(StatusCode::SERVICE_UNAVAILABLE)
            }
        }
    }
}

struct StateStore {
    path: PathBuf,
    entries: std::collections::BTreeMap<Uuid, u64>,
    signup_only: bool,
}

impl StateStore {
    fn new(path: PathBuf, initial: Vec<config::Entry>) -> Self {
        let mut entries: std::collections::BTreeMap<Uuid, u64> = std::collections::BTreeMap::new();
        for entry in initial {
            entries
                .entry(entry.wid)
                .and_modify(|epoch| *epoch = (*epoch).max(entry.epoch))
                .or_insert(entry.epoch);
        }
        Self {
            path,
            entries,
            signup_only: false,
        }
    }

    fn snapshot(&self) -> Vec<config::Entry> {
        self.entries
            .iter()
            .map(|(&wid, &epoch)| config::Entry { wid, epoch })
            .collect()
    }

    async fn flush(&self, wid: Uuid) -> ControlResult {
        let path = self.path.clone();
        let entries = self.snapshot();
        match tokio::task::spawn_blocking(move || config::write_state_file(&path, &entries)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(err)) => {
                eprintln!(
                    "WARN: W {wid} failed to persist state file {}: {err}",
                    self.path.display()
                );
            }
            Err(err) => {
                eprintln!(
                    "WARN: W {wid} state file persistence task failed ({}): {err}",
                    self.path.display()
                );
            }
        }
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }

    async fn record(&mut self, entry: config::Entry, provision: bool) -> ControlResult {
        let config::Entry { wid, epoch } = entry;
        if self.signup_only && !provision && !self.entries.contains_key(&wid) {
            return Ok(());
        }
        if !provision && self.entries.get(&wid) == Some(&epoch) && self.path.exists() {
            return Ok(());
        }
        let previous = self.entries.insert(wid, epoch);
        if let Err(status) = self.flush(wid).await
            && provision
        {
            // A retry against an already running slot must retry persistence.
            self.entries.remove(&wid);
            if let Some(old) = previous {
                self.entries.insert(wid, old);
            }
            return Err(status);
        }
        Ok(())
    }
}

struct MultiWorkspaceHost {
    slots: RwLock<HashMap<Uuid, WorkspaceSlot>>,
    // Lifecycle changes and optional state_file persistence share one lock so
    // disk snapshots always match serialized activate/deactivate order.
    changes: Mutex<LifecycleState>,
    shutdown: CancellationToken,
    factory: Arc<dyn Factory>,
    incoming: Key,
    bridge: Key,
    admin: Key,
    nonces: Mutex<HashMap<String, i64>>,
}

impl MultiWorkspaceHost {
    #[cfg(any(test, feature = "compose-fixtures"))]
    fn new(factory: Arc<dyn Factory>, incoming: Key, bridge: Key, admin: Key) -> Result<Arc<Self>> {
        Self::new_with_state(factory, incoming, bridge, admin, None)
    }

    fn new_with_state(
        factory: Arc<dyn Factory>,
        incoming: Key,
        bridge: Key,
        admin: Key,
        state_file: Option<StateStore>,
    ) -> Result<Arc<Self>> {
        if incoming.same_as(&bridge) || incoming.same_as(&admin) || bridge.same_as(&admin) {
            return Err(CoreError::Invalid);
        }
        Ok(Arc::new(Self {
            slots: Default::default(),
            changes: Mutex::new(LifecycleState {
                state_file,
                deactivated: Default::default(),
            }),
            shutdown: CancellationToken::new(),
            factory,
            incoming,
            bridge,
            admin,
            nonces: Default::default(),
        }))
    }

    async fn activate(&self, entry: config::Entry) -> ControlResult {
        self.activate_inner(entry, false).await
    }

    async fn activate_inner(&self, entry: config::Entry, provision: bool) -> ControlResult {
        self.activate_checked(entry, provision, false)
            .await
            .map_err(InstallError::status)
    }

    async fn activate_startup_entry(
        &self,
        entry: config::Entry,
    ) -> std::result::Result<(), InstallError> {
        self.activate_checked(entry, false, true).await
    }

    async fn activate_checked(
        &self,
        entry: config::Entry,
        provision: bool,
        skip_deactivated: bool,
    ) -> std::result::Result<(), InstallError> {
        let mut lifecycle = self.changes.lock().await;
        let config::Entry { wid, epoch } = entry;
        if self.shutdown.is_cancelled() {
            return Err(InstallError::Permanent(StatusCode::SERVICE_UNAVAILABLE));
        }
        if skip_deactivated && lifecycle.deactivated.contains(&wid) {
            return Ok(());
        }
        if wid.is_nil() || epoch == 0 || epoch > i64::MAX as u64 {
            return Err(InstallError::Permanent(StatusCode::BAD_REQUEST));
        }
        if !skip_deactivated {
            lifecycle.deactivated.remove(&wid);
        }
        if provision {
            if lifecycle
                .state_file
                .as_ref()
                .is_some_and(|s| s.entries.get(&wid).is_some_and(|e| *e > epoch))
            {
                return Err(InstallError::Permanent(StatusCode::CONFLICT));
            }
            self.factory.provision(entry).await.map_err(|e| match e {
                CoreError::Forbidden => InstallError::Permanent(StatusCode::FORBIDDEN),
                CoreError::Invalid => InstallError::Permanent(StatusCode::SERVICE_UNAVAILABLE),
                _ => InstallError::Retryable(StatusCode::SERVICE_UNAVAILABLE),
            })?;
        }
        let previous = {
            let mut slots = self.slots.write().await;
            if let Some(slot) = slots.get(&wid) {
                if slot.ready() {
                    if slot.epoch != epoch {
                        return Err(InstallError::Permanent(StatusCode::CONFLICT));
                    }
                    drop(slots);
                    if let Some(store) = lifecycle.state_file.as_mut() {
                        store
                            .record(entry, provision)
                            .await
                            .map_err(InstallError::Retryable)?;
                    }
                    return Ok(());
                }
                if slot.epoch > epoch {
                    return Err(InstallError::Permanent(StatusCode::CONFLICT));
                }
            }
            slots.remove(&wid)
        };
        if let Some(previous) = previous {
            previous.stop(true).await.map_err(InstallError::Retryable)?;
        }
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => {
                return Err(InstallError::Permanent(StatusCode::SERVICE_UNAVAILABLE));
            }
            result = timeout(START_LIMIT, self.install(entry)) =>
                result.unwrap_or(Err(InstallError::Retryable(StatusCode::GATEWAY_TIMEOUT)))?,
        };
        if let Some(store) = lifecycle.state_file.as_mut() {
            store
                .record(entry, provision)
                .await
                .map_err(InstallError::Retryable)?;
        }
        Ok(())
    }

    async fn install(&self, entry: config::Entry) -> std::result::Result<(), InstallError> {
        let config::Entry { wid, epoch } = entry;
        let shutdown = self.shutdown.child_token();
        // Revocation must follow the last receipt, not start the normal drain.
        let revoked = CancellationToken::new();
        let revoke = revoked.clone().drop_guard();
        let cancel = shutdown.clone().drop_guard();
        let Application { state, router } = self
            .factory
            .prepare(entry, revoked, shutdown.clone())
            .await
            .map_err(|err| match err {
                CoreError::Invalid | CoreError::Forbidden | CoreError::Conflict => {
                    InstallError::Permanent(StatusCode::SERVICE_UNAVAILABLE)
                }
                _ => InstallError::Retryable(StatusCode::SERVICE_UNAVAILABLE),
            })?;
        let (accepting, mut pending) = mpsc::channel(1);
        let drain = accepting.downgrade();
        let (ready, started) = oneshot::channel();
        let stopping = shutdown.clone();
        let server = Box::pin(async move {
            // supervise_checked only polls this after activation, journal
            // recovery, registry validation and job startup.
            ready
                .send(())
                .map_err(|_| io::Error::other("activation abandoned"))?;
            stopping.cancelled().await;
            // Lease loss can cancel this application without an admin
            // removal. The registry must not keep its own drain open.
            drop(accepting);
            timeout(http::DRAIN_TIMEOUT, pending.recv())
                .await
                .map_err(|_| io::Error::other("workspace drain timed out"))?;
            Ok(())
        });
        let run = self.factory.run(state.clone(), server);
        let mut supervisor = JoinSet::new();
        supervisor.spawn(async move {
            let (_cancel, _revoke) = (cancel, revoke);
            let result = run.await;
            if result.is_err() || !shutdown.is_cancelled() {
                eprintln!("WARN: W {wid} supervisor stopped unexpectedly");
            }
            result
        });
        // The JoinSet aborts an abandoned startup on drop.
        if started.await.is_err() {
            let retryable = matches!(
                timeout(Duration::from_secs(1), supervisor.join_next()).await,
                Ok(Some(Ok(Err(ref err)))) if err.kind() == io::ErrorKind::TimedOut
            );
            return Err(if retryable {
                InstallError::Retryable(StatusCode::SERVICE_UNAVAILABLE)
            } else {
                InstallError::Permanent(StatusCode::SERVICE_UNAVAILABLE)
            });
        }
        let mut slots = self.slots.write().await;
        if state.shutdown.is_cancelled() {
            return Err(InstallError::Retryable(StatusCode::SERVICE_UNAVAILABLE));
        }
        slots.insert(
            wid,
            WorkspaceSlot {
                wid,
                epoch,
                state,
                router,
                drain,
                supervisor,
            },
        );
        Ok(())
    }

    async fn deactivate(&self, wid: Uuid, epoch: u64) -> ControlResult {
        let mut lifecycle = self.changes.lock().await;
        let removed = {
            let mut slots = self.slots.write().await;
            if slots.get(&wid).is_some_and(|s| s.epoch != epoch) {
                return Err(StatusCode::CONFLICT);
            }
            slots.remove(&wid).map(|slot| {
                let was_ready = slot.ready();
                (slot, was_ready)
            })
        };
        let was_removed = removed.is_some();
        if let Some((slot, was_ready)) = removed {
            slot.stop(!was_ready).await?;
        }
        lifecycle.deactivated.insert(wid);
        if let Some(store) = lifecycle.state_file.as_mut()
            && (was_removed || store.entries.get(&wid) == Some(&epoch))
            && store.entries.remove(&wid).is_some()
        {
            let _ = store.flush(wid).await;
        }
        Ok(())
    }

    async fn stop(&self) {
        self.shutdown.cancel();
        let _change = self.changes.lock().await;
        let slots = std::mem::take(&mut *self.slots.write().await);
        join_all(slots.into_values().map(|slot| {
            let was_ready = slot.ready();
            slot.stop(!was_ready)
        }))
        .await;
        self.factory.close().await;
    }
}

/// Exercise the production lifecycle, dispatch and signed admin routers with
/// test applications that supply their own auth and database fixtures.
#[cfg(feature = "compose-fixtures")]
pub fn fixture_routers(
    incoming: Key,
    bridge: Key,
    admin: Key,
    prepare: impl Fn(Uuid, u64, CancellationToken) -> Result<Application> + Send + Sync + 'static,
) -> Result<(Router, Router)> {
    struct Fixture<F>(F);
    impl<F> Factory for Fixture<F>
    where
        F: Fn(Uuid, u64, CancellationToken) -> Result<Application> + Send + Sync,
    {
        fn prepare(
            &self,
            entry: config::Entry,
            _: CancellationToken,
            shutdown: CancellationToken,
        ) -> BoxFuture<'_, Result<Application>> {
            Box::pin(async move { (self.0)(entry.wid, entry.epoch, shutdown) })
        }
        fn run(&self, _: Arc<http::AppState>, server: Server) -> Server {
            server
        }
    }
    let host = MultiWorkspaceHost::new(Arc::new(Fixture(prepare)), incoming, bridge, admin)?;
    Ok((host.business_router(), host.admin_router()))
}

async fn activate_startup(
    host: &MultiWorkspaceHost,
    entries: Vec<config::Entry>,
    initial_backoff: Duration,
    max_backoff: Duration,
    retry_window: Duration,
) {
    let mut pending = Vec::new();
    for entry in entries {
        if host.shutdown.is_cancelled() {
            return;
        }
        match host.activate_startup_entry(entry).await {
            Ok(()) => {}
            Err(err) if err.retryable() => {
                eprintln!(
                    "WARN: W {} unavailable on startup ({}), will retry",
                    entry.wid,
                    err.status()
                );
                pending.push(entry);
            }
            Err(err) => {
                eprintln!(
                    "WARN: W {} unavailable on startup ({})",
                    entry.wid,
                    err.status()
                );
            }
        }
    }
    if pending.is_empty() {
        return;
    }
    let deadline = tokio::time::Instant::now() + retry_window;
    let mut delay = initial_backoff;
    while !pending.is_empty() && !host.shutdown.is_cancelled() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let wait = delay.min(remaining);
        delay = delay.saturating_mul(2).min(max_backoff);
        tokio::select! {
            biased;
            () = host.shutdown.cancelled() => return,
            () = tokio::time::sleep(wait) => {}
        }
        let batch = std::mem::take(&mut pending);
        for entry in batch {
            if host.shutdown.is_cancelled() {
                return;
            }
            match host.activate_startup_entry(entry).await {
                Ok(()) => {}
                Err(err) if err.retryable() => pending.push(entry),
                Err(err) => {
                    eprintln!(
                        "WARN: W {} startup retry aborted ({})",
                        entry.wid,
                        err.status()
                    );
                }
            }
        }
    }
    for entry in pending {
        eprintln!(
            "WARN: W {} unavailable after startup retries exhausted",
            entry.wid
        );
    }
}

pub(super) async fn start(path: PathBuf) -> io::Result<()> {
    if cfg!(feature = "account-canary") {
        return Err(io::Error::other(
            "multi-workspace service requires Plain mode (build with --features local-compose, without account-canary)",
        ));
    }
    let (settings, host) = config::load(&path)
        .map_err(|_| io::Error::other("invalid multi-workspace configuration"))?;
    let listener = TcpListener::bind(settings.listen).await?;
    let admin = TcpListener::bind(settings.admin_listen).await?;
    let operator = memory_admin::bind(&host).await?;
    let initial = activate_startup(
        &host,
        settings.workspaces,
        STARTUP_INITIAL_BACKOFF,
        STARTUP_MAX_BACKOFF,
        STARTUP_RETRY_WINDOW,
    );
    let business = async {
        let _cancel = host.shutdown.clone().drop_guard();
        let serve = transport::serve(listener, host.business_router(), host.shutdown.clone());
        tokio::pin!(serve);
        tokio::select! {
            result = &mut serve => result,
            () = host.shutdown.cancelled() => timeout(STOP_LIMIT, serve).await
                .map_err(|_| io::Error::other("W listener drain timeout"))?,
        }
    };
    let control = async {
        let _cancel = host.shutdown.clone().drop_guard();
        http::serve(admin, host.admin_router(), host.shutdown.clone()).await
    };
    let cleanup = async {
        host.shutdown.cancelled().await;
        host.stop().await;
    };
    let dashboard = memory_admin::serve(operator, host.clone());
    let (business, control, (), (), dashboard) =
        tokio::join!(business, control, cleanup, initial, dashboard);
    business.and(control).and(dashboard)
}
