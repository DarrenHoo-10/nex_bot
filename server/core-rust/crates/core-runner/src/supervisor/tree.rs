use process_wrap::tokio::ChildWrapper;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::OwnedSemaphorePermit;

const FINAL_WAIT: Duration = Duration::from_secs(5);

pub(super) struct Tree {
    pub child: Box<dyn ChildWrapper>,
    resources: Option<(TempDir, OwnedSemaphorePermit)>,
    #[cfg(unix)]
    group: nix::unistd::Pid,
}

impl Tree {
    pub fn new(
        child: Box<dyn ChildWrapper>,
        home: TempDir,
        slot: OwnedSemaphorePermit,
    ) -> core_domain::Result<Self> {
        #[cfg(unix)]
        let group = nix::unistd::Pid::from_raw(
            child
                .id()
                .and_then(|n| i32::try_from(n).ok())
                .filter(|n| *n > 1)
                .ok_or(core_domain::CoreError::Internal)?,
        );
        Ok(Self {
            child,
            resources: Some((home, slot)),
            #[cfg(unix)]
            group,
        })
    }

    fn quarantine(&mut self) {
        // No evidence of exit: fence this slot and preserve the directory.
        if let Some((home, slot)) = self.resources.take() {
            slot.forget();
            let _ = home.keep();
            eprintln!("runner tree cleanup timed out, slot quarantined");
        }
    }

    #[cfg(windows)]
    pub async fn reap(mut self, grace: Duration) {
        use tokio::time::timeout;
        if !matches!(timeout(grace, self.child.wait()).await, Ok(Ok(_))) {
            let _ = self.child.start_kill();
            if !matches!(timeout(FINAL_WAIT, self.child.wait()).await, Ok(Ok(_))) {
                self.quarantine();
            }
        }
    }

    #[cfg(unix)]
    pub async fn reap(self, grace: Duration) {
        // Retain the unreaped leader as a reservation of the PGID. Linux can
        // peek with WNOWAIT; nix has no waitid on macOS so give it full grace.
        #[cfg(target_os = "linux")]
        {
            use nix::sys::wait::{Id, WaitPidFlag as F, WaitStatus, waitid};
            let end = tokio::time::Instant::now() + grace;
            while tokio::time::Instant::now() < end {
                if !matches!(
                    waitid(Id::Pid(self.group), F::WEXITED | F::WNOHANG | F::WNOWAIT),
                    Ok(WaitStatus::StillAlive)
                ) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        #[cfg(not(target_os = "linux"))]
        tokio::time::sleep(grace).await;
        // Same cleanup path even if the async task is dropped mid-grace.
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
    }
}

#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        use nix::{
            errno::Errno,
            sys::signal::{Signal, killpg},
        };
        // Our only signal precedes the only reap. A later PID reuse can at
        // worst quarantine a slot, never signal someone else's new group.
        let _ = killpg(self.group, Signal::SIGKILL);
        let end = std::time::Instant::now() + FINAL_WAIT;
        while std::time::Instant::now() < end {
            // Linux init (or a subreaper) and macOS launchd own orphaned
            // grandchildren. waitpid alone cannot establish that they exited.
            if matches!(self.child.try_wait(), Ok(Some(_)))
                && killpg(self.group, None) == Err(Errno::ESRCH)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.quarantine();
    }
}
