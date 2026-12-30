//! One speculative Pi process across all workspaces in this host process.
//! Only the capacity is shared. Each supervisor owns its own mailbox and tree.
//! No run data, even a run id, crosses the mailbox.
use super::{
    Supervisor,
    admission::Resource,
    launch_runner,
    tree::{Reaper, Tree},
};
use core_wire::health::children::Kind;
use std::{
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{Semaphore, mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod tests;

static CAPACITY: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
const LOAD: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(120);
const BACKOFF: Duration = Duration::from_secs(30);
const MARKER: &[u8] = b"\x1ePI_LOADED\x1e";

// A cold child may require proxy credentials. Never inherit them speculatively
// or change its networking by silently removing the proxy on warm starts.
pub(super) fn safe_environment(cmd: &tokio::process::Command) -> bool {
    cmd.as_std().get_envs().all(|(key, value)| {
        let Some(value) = value else { return true };
        match key.to_str() {
            Some("HTTP_PROXY" | "HTTPS_PROXY" | "http_proxy" | "https_proxy") => {
                let Some(url) = value.to_str() else {
                    return false;
                };
                if url.is_empty() {
                    return true;
                }
                let Some(host) = url
                    .strip_prefix("http://")
                    .or_else(|| url.strip_prefix("https://"))
                else {
                    return false;
                };
                host.trim_end_matches('/')
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
            }
            Some("NODE_USE_ENV_PROXY") => matches!(value.to_str(), Some("0" | "1" | "")),
            Some("NO_PROXY" | "no_proxy") => value.to_str().is_some_and(|v| !v.contains('@')),
            _ => true,
        }
    })
}

enum Request {
    Take(oneshot::Sender<Tree>),
    Evict(oneshot::Sender<()>),
    Refill,
}

pub struct PiPrewarm {
    tx: mpsc::Sender<Request>,
    shutdown: CancellationToken,
}

pub(super) struct Refill(mpsc::WeakSender<Request>);
impl Refill {
    pub(super) fn belongs_to(&self, pool: &PiPrewarm) -> bool {
        self.0.upgrade().is_some_and(|tx| tx.same_channel(&pool.tx))
    }

    pub(super) fn request(&self) {
        if let Some(tx) = self.0.upgrade() {
            let _ = tx.try_send(Request::Refill);
        }
    }
}

impl Supervisor {
    /// Explicit opt-in for the packaged adapter only. A fake peer, maintenance
    /// run or alternative launcher always keeps the ordinary cold path.
    pub fn enable_pi_prewarm(&mut self, shutdown: CancellationToken) {
        let [script] = self.arguments.as_slice() else {
            return;
        };
        let node = if cfg!(windows) { "node.exe" } else { "node" };
        if self.prewarm.is_some()
            || !self.executable.is_absolute()
            || self.executable.file_name().is_none_or(|name| name != node)
            || !std::path::Path::new(script).is_absolute()
            || !std::path::Path::new(script).ends_with("server/core-rust/pi-runner/index.ts")
        {
            return;
        }
        self.prewarm = Some(PiPrewarm::start(self, shutdown, CAPACITY.clone(), IDLE));
    }
}

impl PiPrewarm {
    fn start(
        supervisor: &Supervisor,
        shutdown: CancellationToken,
        capacity: Arc<Semaphore>,
        ttl: Duration,
    ) -> Self {
        let (tx, rx) = mpsc::channel(4);
        let worker = Worker {
            executable: supervisor.executable.clone(),
            arguments: supervisor.arguments.clone(),
            chat: supervisor.chat_slots.clone(),
            reaper: supervisor.reaper.clone(),
            capacity,
            ttl,
            rx,
            shutdown: shutdown.clone(),
        };
        let guard = worker.reaper.live_guard();
        tokio::spawn(worker.run(guard));
        let pool = Self { tx, shutdown };
        pool.refill_handle().request();
        pool
    }

    pub(super) fn stopping(&self) -> bool {
        self.shutdown.is_cancelled()
    }

    pub(super) async fn reserve(&self, slots: &Arc<Semaphore>) -> core_domain::Result<Resource> {
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => Err(core_domain::CoreError::Busy),
            resource = self.take_or_cold(slots) => resource,
        }
    }

    async fn take_or_cold(&self, slots: &Arc<Semaphore>) -> core_domain::Result<Resource> {
        if let Some(tree) = self.take().await {
            return Ok(Resource::Warm(Box::new(tree), self.refill_handle()));
        }
        // Queue on the real semaphore first. A speculative try_acquire
        // cannot steal a release from this waiter. If the idle child is
        // still loading or Take timed out, evict only while blocked: the
        // receiver closes on cancellation, including a late mailbox send.
        let permit = slots.clone().acquire_owned();
        tokio::pin!(permit);
        let (evict, _waiting) = oneshot::channel();
        tokio::select! {
            biased;
            result = &mut permit => result,
            _ = self.tx.send(Request::Evict(evict)) => permit.await,
        }
        .map(Resource::Cold)
        .map_err(|_| core_domain::CoreError::Busy)
    }

    pub(super) fn refill_handle(&self) -> Refill {
        Refill(self.tx.downgrade())
    }

    pub(super) async fn take(&self) -> Option<Tree> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Request::Take(tx)).ok()?;
        // Bound handoff latency. A cold start still needs a real free slot.
        timeout(Duration::from_millis(25), rx).await.ok()?.ok()
    }
}

struct Worker {
    executable: PathBuf,
    arguments: Vec<OsString>,
    chat: Arc<Semaphore>,
    reaper: Reaper,
    capacity: Arc<Semaphore>,
    ttl: Duration,
    rx: mpsc::Receiver<Request>,
    shutdown: CancellationToken,
}

impl Worker {
    async fn run(mut self, mut guard: tokio::sync::watch::Receiver<()>) {
        let shutdown = self.shutdown.clone();
        let mut retry = Instant::now();
        while !self.reaper.stopping() && !self.shutdown.is_cancelled() {
            let request = tokio::select! {
                biased;
                _ = guard.changed() => break,
                () = shutdown.cancelled() => break,
                request = self.rx.recv() => request,
            };
            match request {
                None => break,
                Some(Request::Take(_) | Request::Evict(_)) => continue,
                Some(Request::Refill) => (),
            }
            if self.rx.is_closed() {
                break;
            }
            // Refill only on demand. If both chat slots are live there is no
            // room in the signed child roster. Reap will request another fill.
            if Instant::now() < retry {
                continue;
            }
            let Ok(permit) = self.chat.clone().try_acquire_owned() else {
                continue;
            };
            let Ok(speculation) = self.capacity.clone().try_acquire_owned() else {
                continue;
            };
            let began = Instant::now();
            let tree = launch_runner(
                &self.executable,
                &self.arguments,
                Kind::Chat,
                permit,
                self.reaper.clone(),
                true,
            );
            let failed = match tree {
                Ok(mut tree) => {
                    tree.speculative(speculation);
                    let result = tokio::select! {
                        biased;
                        _ = guard.changed() => Idle::Stop,
                        () = shutdown.cancelled() => Idle::Stop,
                        result = self.wait(&mut tree, began) => result,
                    };
                    let failed = matches!(result, Idle::Failed | Idle::Claim(_));
                    match result {
                        Idle::Claim(reply)
                            if !tree.peek()
                                && !self.reaper.stopping()
                                && !self.shutdown.is_cancelled() =>
                        {
                            match reply.send(tree) {
                                Ok(()) => continue,
                                Err(returned) => tree = returned,
                            }
                        }
                        Idle::Stop => {
                            let _ = tree.reap(Duration::ZERO).await;
                            break;
                        }
                        _ => (),
                    }
                    let _ = tree.reap(Duration::ZERO).await;
                    failed
                }
                Err(_) => true,
            };
            if failed {
                eprintln!("runner prewarm failed");
                retry = Instant::now() + BACKOFF;
            }
        }
    }

    async fn wait(&mut self, tree: &mut Tree, began: Instant) -> Idle {
        let Ok(child) = tree.child() else {
            return Idle::Failed;
        };
        let Some(mut stdout) = child.stdout().take() else {
            return Idle::Failed;
        };
        let Some(mut stderr) = child.stderr().take() else {
            return Idle::Failed;
        };
        let mut buf = [0; 4096];
        let mut budget = 64 * 1024;
        let mut matched = 0;
        let mut ready = false;
        let mut expires = began + LOAD;
        // A descendant can inherit the pipes after a leader crash.
        let mut probe = tokio::time::interval(Duration::from_secs(1));
        probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = sleep_until(expires) => return if ready { Idle::Expired } else { Idle::Failed },
                _ = probe.tick() => if tree.peek() { return Idle::Failed },
                // Before Hello, any stdout (including EOF) is a failed candidate.
                _ = stdout.read_u8() => return Idle::Failed,
                request = self.rx.recv() => match request {
                    None => return Idle::Stop,
                    Some(Request::Refill) => (),
                    Some(Request::Take(reply)) if ready && !reply.is_closed() => {
                        let Ok(child) = tree.child() else { return Idle::Failed };
                        *child.stdout() = Some(stdout);
                        *child.stderr() = Some(stderr);
                        return Idle::Claim(reply);
                    }
                    Some(Request::Evict(waiting)) if !waiting.is_closed() => return Idle::Expired,
                    Some(Request::Take(_) | Request::Evict(_)) => (),
                },
                read = stderr.read(&mut buf) => {
                    let Ok(n @ 1..) = read else { return Idle::Failed };
                    if n > budget { return Idle::Failed }
                    budget -= n;
                    // Discard diagnostics, including warnings before the marker.
                    // Only accept the bounded content-free import signal.
                    if !ready {
                        for &byte in &buf[..n] {
                            matched = if byte == MARKER[matched] { matched + 1 } else { usize::from(byte == MARKER[0]) };
                            if matched == MARKER.len() {
                                ready = true;
                                expires = Instant::now() + self.ttl;
                                eprintln!("runner prewarm load_ms={}", began.elapsed().as_millis());
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
}

enum Idle {
    Claim(oneshot::Sender<Tree>),
    Failed,
    Expired,
    Stop,
}
