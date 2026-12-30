use process_wrap::tokio::ChildWrapper;
use std::{
    io,
    process::ExitStatus,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    sync::{OwnedSemaphorePermit, oneshot},
    time::{sleep, timeout},
};

const FINAL_WAIT: Duration = Duration::from_secs(5);
// Normal foreground cleanup gets up to 2s grace + 5s final wait.
// Leave room for a quarantine pass within the workspace's 15s drain.
const DRAIN: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

#[path = "children.rs"]
mod children;
struct Process {
    registration: Option<children::Registration>,
    child: Box<dyn ChildWrapper>,
    home: TempDir,
    slot: OwnedSemaphorePermit,
    speculative: Option<OwnedSemaphorePermit>,
    // Dropped last, after the directory and both permits, even on quarantine.
    _live: tokio::sync::watch::Receiver<()>,
    #[cfg(unix)]
    group: nix::unistd::Pid,
    signalled: bool,
    leader: Option<ExitStatus>,
}

impl Process {
    fn terminate(&mut self) {
        if let Some(r) = &self.registration {
            r.retiring();
        }
        if self.signalled || self.leader.is_some() {
            return;
        }
        // The only signal is sent BEFORE reaping the leader. Once its PID can
        // be reused all later probes must be read-only, including after Drop.
        self.signalled = true;
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, killpg};
            let _ = killpg(self.group, Signal::SIGKILL);
        }
        #[cfg(windows)]
        let _ = self.child.start_kill();
    }

    fn empty(&mut self) -> bool {
        if self.leader.is_none() {
            self.leader = match &self.registration {
                Some(r) => r.wait(&mut *self.child),
                None => self.child.try_wait().ok().flatten(),
            };
        }
        if self.leader.is_none() {
            return false;
        }
        // waitpid only sees direct children. macOS launchd or Linux init can
        // own grandchildren after leader exit. Windows try_wait checks the job.
        #[cfg(unix)]
        {
            nix::sys::signal::killpg(self.group, None) == Err(nix::errno::Errno::ESRCH)
        }
        #[cfg(windows)]
        {
            true
        }
    }
}

enum Work {
    Check(Process),
    Shutdown(oneshot::Sender<()>),
}

#[derive(Default)]
struct Health {
    roster: Arc<Mutex<children::Roster>>,
    count: AtomicUsize,
    stopping: AtomicBool,
    stopped: tokio_util::sync::CancellationToken,
    live: tokio::sync::watch::Sender<()>,
    // A shutdown with surviving processes must not advertise reusable slots.
    retired: Mutex<Vec<OwnedSemaphorePermit>>,
}
impl Health {
    fn retire(&self, p: Process) {
        if let Some(r) = &p.registration {
            r.lost();
        }
        let _ = p.home.keep();
        let mut retired = self.retired.lock().unwrap_or_else(|e| e.into_inner());
        retired.push(p.slot);
        retired.extend(p.speculative);
    }
}

/// Shared for all runs of a scheduler. One low-frequency worker also handles
/// cleanup when Tokio tears down the task before its async reap can finish.
#[derive(Clone)]
pub struct Reaper {
    tx: mpsc::Sender<Work>,
    health: Arc<Health>,
}
impl Reaper {
    pub fn new() -> io::Result<Self> {
        Self::with_period(Duration::from_secs(1))
    }

    fn with_period(period: Duration) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let health = Arc::new(Health::default());
        let stats = health.clone();
        std::thread::Builder::new()
            .name("runner-reaper".into())
            .spawn(move || {
                let mut pending = Vec::new();
                loop {
                    match rx.recv_timeout(period) {
                        Ok(Work::Check(p)) => pending.push(p),
                        Ok(Work::Shutdown(done)) => {
                            for mut p in pending.drain(..) {
                                if p.empty() {
                                    drop(p);
                                    stats.count.fetch_sub(1, Ordering::Release);
                                } else {
                                    stats.retire(p);
                                }
                            }
                            let _ = done.send(());
                            return;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) if pending.is_empty() => return,
                        Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(period),
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                    }
                    let mut i = 0;
                    while i < pending.len() {
                        if pending[i].empty() {
                            drop(pending.swap_remove(i));
                            stats.count.fetch_sub(1, Ordering::Release);
                        } else {
                            i += 1;
                        }
                    }
                }
            })?;
        Ok(Self { tx, health })
    }

    fn submit(&self, p: Process) {
        self.health.count.fetch_add(1, Ordering::Release);
        if let Err(mpsc::SendError(Work::Check(p))) = self.tx.send(Work::Check(p)) {
            self.health.retire(p);
        }
    }

    pub fn quarantined(&self) -> usize {
        self.health.count.load(Ordering::Acquire)
    }
    pub fn stopping(&self) -> bool {
        self.health.stopping.load(Ordering::Acquire)
    }

    // Subscribe before checking stopping(). The receiver is also a join
    // guard that follows each process into the background reaper.
    pub(super) fn live_guard(&self) -> tokio::sync::watch::Receiver<()> {
        self.health.live.subscribe()
    }

    /// Only the owning lifecycle may stop admission. Drain idle, active and
    /// quarantined trees concurrently with the host's job/HTTP shutdown.
    pub async fn shutdown(&self) {
        if self.health.stopping.swap(true, Ordering::AcqRel) {
            let _ = timeout(
                DRAIN + Duration::from_secs(1),
                self.health.stopped.cancelled(),
            )
            .await;
            return;
        }
        self.health.live.send_replace(());
        if timeout(DRAIN, self.health.live.closed()).await.is_err() {
            eprintln!(
                "WARN: runner drain timed out remaining={}",
                self.health.live.receiver_count()
            );
        }
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Work::Shutdown(tx)).is_ok()
            && !matches!(timeout(Duration::from_secs(1), rx).await, Ok(Ok(())))
        {
            eprintln!("WARN: runner reaper did not acknowledge shutdown");
        }
        self.health.stopped.cancel();
    }
}

#[cfg(target_os = "macos")]
fn watch(group: nix::unistd::Pid) -> nix::Result<nix::sys::event::Kqueue> {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
    let queue = Kqueue::new()?;
    let event = KEvent::new(
        group.as_raw() as usize,
        EventFilter::EVFILT_PROC,
        EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
        FilterFlag::NOTE_EXIT,
        0,
        0,
    );
    queue.kevent(&[event], &mut [], None)?;
    Ok(queue)
}

#[cfg(any(target_os = "macos", test))]
fn registration<T>(result: Result<T, i32>, esrch: i32) -> (Option<T>, bool) {
    match result {
        Ok(watch) => (Some(watch), false),
        // The leader has not been reaped. Its PID cannot have been reused.
        Err(code) if code == esrch => (None, true),
        Err(code) => {
            // Fall back to the bounded wait in reap_with_limit.
            eprintln!("runner exit watch unavailable errno={code}");
            (None, false)
        }
    }
}

pub(super) struct Tree {
    process: Option<Process>,
    reaper: Reaper,
    exited: bool,
    #[cfg(target_os = "macos")]
    watch: Option<nix::sys::event::Kqueue>,
}

impl Tree {
    fn new(
        child: Box<dyn ChildWrapper>,
        home: TempDir,
        slot: OwnedSemaphorePermit,
        reaper: Reaper,
        live: tokio::sync::watch::Receiver<()>,
    ) -> core_domain::Result<Self> {
        #[cfg(unix)]
        let group = nix::unistd::Pid::from_raw(
            child
                .id()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n > 1)
                .ok_or(core_domain::CoreError::Internal)?,
        );
        #[cfg(target_os = "macos")]
        let (watch, exited) = registration(
            watch(group).map_err(|e| e as i32),
            nix::errno::Errno::ESRCH as i32,
        );
        #[cfg(not(target_os = "macos"))]
        let exited = false;
        Ok(Self {
            process: Some(Process {
                registration: None,
                child,
                home,
                slot,
                speculative: None,
                _live: live,
                signalled: false,
                leader: None,
                #[cfg(unix)]
                group,
            }),
            reaper,
            exited,
            #[cfg(target_os = "macos")]
            watch,
        })
    }

    pub fn child(&mut self) -> core_domain::Result<&mut Box<dyn ChildWrapper>> {
        self.process
            .as_mut()
            .map(|p| &mut p.child)
            .ok_or(core_domain::CoreError::Internal)
    }

    pub(super) fn speculative(&mut self, permit: OwnedSemaphorePermit) {
        self.process.as_mut().expect("new tree").speculative = Some(permit);
    }

    // Keep the chat permit in the process, releasing only the host's
    // speculative allowance. Failed or abandoned transfers keep both.
    pub(super) fn activate(
        &mut self,
        slots: &Arc<tokio::sync::Semaphore>,
    ) -> core_domain::Result<()> {
        let p = self
            .process
            .as_mut()
            .ok_or(core_domain::CoreError::Internal)?;
        if !Arc::ptr_eq(p.slot.semaphore(), slots) || p.speculative.is_none() {
            return Err(core_domain::CoreError::Invalid);
        }
        p.speculative = None;
        Ok(())
    }

    // Poll without reaping: Linux has waitid(WNOWAIT), Darwin provides
    // EVFILT_PROC/NOTE_EXIT. Register kqueue at spawn, before the first RPC.
    pub(super) fn peek(&mut self) -> bool {
        if self.exited {
            if let Some(r) = self.process.as_ref().and_then(|p| p.registration.as_ref()) {
                r.retiring();
            }
            return true;
        }
        let Some(p) = self.process.as_mut() else {
            return true;
        };
        #[cfg(target_os = "linux")]
        {
            use nix::sys::wait::{Id, WaitPidFlag as F, WaitStatus, waitid};
            self.exited = matches!(waitid(Id::Pid(p.group),F::WEXITED|F::WNOHANG|F::WNOWAIT),Ok(s) if s!=WaitStatus::StillAlive);
        }
        #[cfg(target_os = "macos")]
        {
            use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent};
            let mut events = [KEvent::new(
                p.group.as_raw() as usize,
                EventFilter::EVFILT_PROC,
                EvFlags::empty(),
                FilterFlag::empty(),
                0,
                0,
            )];
            if let Some(queue) = &self.watch {
                self.exited = matches!(
                    queue.kevent(
                        &[],
                        &mut events,
                        Some(nix::libc::timespec {
                            tv_sec: 0,
                            tv_nsec: 0
                        })
                    ),
                    Ok(1)
                );
            }
        }
        #[cfg(windows)]
        {
            self.exited = p.empty() || p.child.id().is_none();
        }
        if self.exited
            && let Some(r) = &p.registration
        {
            r.retiring();
        }
        self.exited
    }

    pub async fn exited(&mut self) {
        while !self.peek() {
            sleep(POLL).await;
        }
    }

    pub async fn reap(self, grace: Duration) -> Option<ExitStatus> {
        self.reap_with_limit(grace, FINAL_WAIT).await
    }

    async fn reap_with_limit(mut self, grace: Duration, limit: Duration) -> Option<ExitStatus> {
        let _ = timeout(grace, self.exited()).await;
        let p = self.process.as_mut()?;
        p.terminate();
        if timeout(limit, async {
            while !p.empty() {
                sleep(POLL).await;
            }
        })
        .await
        .is_err()
        {
            eprintln!("runner cleanup deferred");
            return p.leader;
        }
        let status = p.leader;
        drop(self.process.take());
        status
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(mut p) = self.process.take() {
            p.terminate();
            self.reaper.submit(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use process_wrap::tokio::{CommandWrap, KillOnDrop};
    use std::path::PathBuf;
    use tokio::sync::Semaphore;

    #[test]
    fn watch_registration_distinguishes_early_exit_from_unavailable_monitor() {
        let esrch = 3;
        assert_eq!(registration(Ok(7), esrch), (Some(7), false));
        assert_eq!(registration::<i32>(Err(esrch), esrch), (None, true));
        assert_eq!(registration::<i32>(Err(24), esrch), (None, false));
    }

    async fn slow_tree(reaper: Reaper) -> (Tree, Arc<Semaphore>, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().to_owned();
        let slots = Arc::new(Semaphore::new(1));
        let permit = slots.clone().acquire_owned().await.unwrap();
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|p| p.is_file())
            .unwrap();
        let mut cmd = CommandWrap::with_new(node, |cmd| {
            cmd.env_clear().args(["-e", "setTimeout(()=>{}, 500)"]);
            #[cfg(windows)]
            cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
            #[cfg(unix)]
            cmd.process_group(0);
        });
        cmd.wrap(KillOnDrop);
        #[cfg(windows)]
        cmd.wrap(process_wrap::tokio::JobObject);
        let mut tree = Tree::spawn(
            &mut cmd,
            core_wire::health::children::Kind::Chat,
            home,
            permit,
            reaper.clone(),
        )
        .unwrap();
        // A synthetic helper must never leak its script in a health response.
        assert!(reaper.workspace_children(core_domain::site::DRILL).is_err());
        // Simulate the interval after the termination signal but before the
        // kernel publishes final status. Do not kill this short-lived fixture.
        tree.process.as_mut().unwrap().signalled = true;
        (tree, slots, path)
    }

    #[tokio::test]
    async fn normal_exit_does_not_consume_the_full_grace_period() {
        let reaper = Reaper::new().unwrap();
        let (mut tree, slots, path) = slow_tree(reaper.clone()).await;
        tree.process.as_mut().unwrap().signalled = false;
        let status = timeout(Duration::from_secs(15), tree.reap(Duration::from_secs(60)))
            .await
            .unwrap()
            .unwrap();
        assert!(status.success());
        assert_eq!(slots.available_permits(), 1);
        assert!(!path.exists());
        assert!(
            reaper
                .workspace_children(core_domain::site::DRILL)
                .unwrap()
                .1
                .is_none()
        );
        reaper.shutdown().await;
        assert!(reaper.workspace_children(core_domain::site::DRILL).is_err());
    }

    #[tokio::test]
    async fn quarantine_rechecks_before_returning_slot_and_removing_home() {
        let reaper = Reaper::with_period(Duration::from_millis(40)).unwrap();
        let (tree, slots, path) = slow_tree(reaper.clone()).await;
        let result = tree
            .reap_with_limit(Duration::ZERO, Duration::from_millis(1))
            .await;
        assert!(result.is_none());
        assert_eq!(reaper.quarantined(), 1);
        assert_eq!(slots.available_permits(), 0);
        assert!(path.is_dir());
        timeout(Duration::from_secs(20), async {
            while reaper.quarantined() != 0 {
                sleep(POLL).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(slots.available_permits(), 1);
        assert!(!path.exists());
        reaper.shutdown().await;
    }

    #[tokio::test]
    async fn shutdown_joins_slow_quarantine_before_returning() {
        let reaper = Reaper::with_period(Duration::from_millis(40)).unwrap();
        let (tree, slots, path) = slow_tree(reaper.clone()).await;
        drop(tree);
        assert_eq!(slots.available_permits(), 0);
        timeout(Duration::from_secs(8), async {
            tokio::join!(reaper.shutdown(), reaper.shutdown());
        })
        .await
        .unwrap();
        assert!(reaper.stopping());
        assert_eq!(reaper.quarantined(), 0);
        assert_eq!(slots.available_permits(), 1);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn dropping_supervision_does_not_wait_on_the_runtime_thread() {
        let reaper = Reaper::with_period(Duration::from_millis(40)).unwrap();
        let (tree, slots, path) = slow_tree(reaper.clone()).await;
        drop(tree);
        assert_eq!(reaper.quarantined(), 1);
        assert_eq!(slots.available_permits(), 0);
        timeout(Duration::from_secs(20), async {
            while path.exists() || reaper.quarantined() > 0 {
                sleep(POLL).await;
            }
        })
        .await
        .unwrap();
        timeout(Duration::from_secs(2), reaper.shutdown())
            .await
            .unwrap();
        assert!(reaper.stopping());
    }
}
