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
#[cfg(test)]
mod tests;
mod transport;

const START_LIMIT: Duration = Duration::from_secs(60);
const STOP_LIMIT: Duration = Duration::from_secs(18);
type Server = BoxFuture<'static, io::Result<()>>;
type ControlResult = std::result::Result<(), StatusCode>;

trait Factory: Send + Sync {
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

struct MultiWorkspaceHost {
    slots: RwLock<HashMap<Uuid, WorkspaceSlot>>,
    changes: Mutex<()>,
    shutdown: CancellationToken,
    factory: Arc<dyn Factory>,
    incoming: Key,
    bridge: Key,
    admin: Key,
    nonces: Mutex<HashMap<String, i64>>,
}

impl MultiWorkspaceHost {
    fn new(factory: Arc<dyn Factory>, incoming: Key, bridge: Key, admin: Key) -> Result<Arc<Self>> {
        if incoming.same_as(&bridge) || incoming.same_as(&admin) || bridge.same_as(&admin) {
            return Err(CoreError::Invalid);
        }
        Ok(Arc::new(Self {
            slots: Default::default(),
            changes: Default::default(),
            shutdown: CancellationToken::new(),
            factory,
            incoming,
            bridge,
            admin,
            nonces: Default::default(),
        }))
    }

    async fn activate(&self, entry: config::Entry) -> ControlResult {
        let _change = self.changes.lock().await;
        let config::Entry { wid, epoch } = entry;
        if self.shutdown.is_cancelled() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if wid.is_nil() || epoch == 0 || epoch > i64::MAX as u64 {
            return Err(StatusCode::BAD_REQUEST);
        }
        let previous = {
            let mut slots = self.slots.write().await;
            if let Some(slot) = slots.get(&wid) {
                if slot.ready() {
                    if slot.epoch != epoch {
                        return Err(StatusCode::CONFLICT);
                    }
                    return Ok(());
                }
                if slot.epoch > epoch {
                    return Err(StatusCode::CONFLICT);
                }
            }
            slots.remove(&wid)
        };
        if let Some(previous) = previous {
            previous.stop(true).await?;
        }
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Err(StatusCode::SERVICE_UNAVAILABLE),
            result = timeout(START_LIMIT, self.install(entry)) =>
                result.unwrap_or(Err(StatusCode::GATEWAY_TIMEOUT)),
        }
    }

    async fn install(&self, entry: config::Entry) -> ControlResult {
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
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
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
        started.await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let mut slots = self.slots.write().await;
        if state.shutdown.is_cancelled() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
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
        let _change = self.changes.lock().await;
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
        if let Some((slot, was_ready)) = removed {
            slot.stop(!was_ready).await?;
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

pub(super) async fn start(path: PathBuf) -> io::Result<()> {
    let (settings, host) = config::load(&path)
        .map_err(|_| io::Error::other("invalid multi-workspace configuration"))?;
    let listener = TcpListener::bind(settings.listen).await?;
    let admin = TcpListener::bind(settings.admin_listen).await?;
    let initial = async {
        for entry in settings.workspaces {
            if host.shutdown.is_cancelled() {
                break;
            }
            if let Err(status) = host.activate(entry).await {
                eprintln!("WARN: W {} unavailable on startup ({status})", entry.wid);
            }
        }
    };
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
    let (business, control, (), ()) = tokio::join!(business, control, cleanup, initial);
    business.and(control)
}
