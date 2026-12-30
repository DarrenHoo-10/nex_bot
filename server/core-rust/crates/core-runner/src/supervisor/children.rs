//! A supervisor and its PDF helper share the same reaper and registry.
//! Only a whitelisted launcher can appear in the signed W status. A job
//! being started, killed or reaped makes the observation inconclusive.
use super::{Reaper, Tree};
use core_domain::{CoreError, Result};
use core_wire::health::children::{Child, Children, Kind};
use process_wrap::tokio::CommandWrap;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tokio::sync::OwnedSemaphorePermit;

#[derive(Default)]
pub(super) struct Roster {
    generation: u64,
    entries: BTreeMap<u64, Option<Child>>,
    failed: bool,
    #[cfg(test)]
    peak: usize,
}
impl Roster {
    fn advance(&mut self) -> Result<u64> {
        let Some(n) = self.generation.checked_add(1) else {
            self.failed = true;
            return Err(CoreError::Busy);
        };
        self.generation = n;
        Ok(n)
    }
    fn sample(&self, base: &str) -> Result<(u64, Option<Children>)> {
        if self.failed {
            return Err(CoreError::Busy);
        }
        if self.entries.is_empty() {
            return Ok((self.generation, None));
        }
        let mut children = self
            .entries
            .values()
            .cloned()
            .collect::<Option<Vec<_>>>()
            .ok_or(CoreError::Busy)?;
        children.sort_unstable_by_key(|c| c.pid);
        let witness = Children {
            workspace_pid: std::process::id(),
            children,
        };
        if !witness.matches(std::process::id(), Some(base)) {
            return Err(CoreError::Busy);
        }
        Ok((self.generation, Some(witness)))
    }
}
pub(super) struct Registration {
    roster: Arc<Mutex<Roster>>,
    token: u64,
}
impl Registration {
    pub(super) fn wait(
        &self,
        child: &mut dyn process_wrap::tokio::ChildWrapper,
    ) -> Option<std::process::ExitStatus> {
        let mut state = self.roster.lock().unwrap_or_else(|p| p.into_inner());
        match child.try_wait() {
            Ok(None) => None,
            Ok(Some(code)) => {
                state.entries.insert(self.token, None);
                let _ = state.advance();
                Some(code)
            }
            Err(_) => {
                state.failed = true;
                None
            }
        }
    }
    pub(super) fn retiring(&self) {
        if let Ok(mut roster) = self.roster.lock()
            && let Some(child) = roster.entries.get_mut(&self.token)
            && child.take().is_some()
        {
            let _ = roster.advance();
        }
    }
    pub(super) fn lost(&self) {
        if let Ok(mut roster) = self.roster.lock() {
            roster.failed = true;
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Ok(mut roster) = self.roster.lock() {
            roster.entries.remove(&self.token);
            let _ = roster.advance();
        }
    }
}
impl Reaper {
    #[cfg(test)]
    pub(in crate::supervisor) fn roster_counts(&self) -> (usize, usize) {
        let state = self.health.roster.lock().unwrap();
        (state.entries.len(), state.peak)
    }

    pub fn workspace_children(&self, base: &str) -> Result<(u64, Option<Children>)> {
        if self.stopping() || self.quarantined() != 0 {
            return Err(CoreError::Busy);
        }
        self.health
            .roster
            .try_lock()
            .map_err(|_| CoreError::Busy)?
            .sample(base)
    }
}
impl Tree {
    pub(in crate::supervisor) fn spawn(
        launch: &mut CommandWrap,
        kind: Kind,
        home: TempDir,
        slot: OwnedSemaphorePermit,
        reaper: Reaper,
    ) -> Result<Self> {
        // Do not admit a health sample in the gap between spawn and registration.
        // Never retain arbitrary command arguments, credentials or environment.
        let shared = reaper.health.roster.clone();
        let mut state = shared.lock().map_err(|_| CoreError::Internal)?;
        let live = reaper.live_guard();
        if reaper.stopping() {
            return Err(CoreError::Busy);
        }
        let token = state.advance()?;
        let cmd = launch.command().as_std();
        let argv = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .take(4)
            .map(|s| s.to_str().filter(|s| s.len() <= 1024).map(str::to_owned))
            .collect::<Option<Vec<_>>>();
        let child = launch.spawn().map_err(|_| CoreError::Internal)?;
        let Some(pid) = child.id().filter(|pid| *pid > 1) else {
            state.failed = true;
            return Err(CoreError::Internal);
        };
        let mut tree =
            Self::new(child, home, slot, reaper, live).inspect_err(|_| state.failed = true)?;
        #[cfg(target_os = "macos")]
        let argv = argv.filter(|_| !tree.exited && tree.watch.is_some());
        let row = argv.map(|argv| Child { pid, kind, argv }).filter(|c| {
            Children {
                workspace_pid: std::process::id(),
                children: vec![c.clone()],
            }
            .matches(std::process::id(), None)
        });
        if state.entries.values().flatten().any(|c| c.pid == pid) {
            state.failed = true;
        }
        state.entries.insert(token, row);
        #[cfg(test)]
        {
            state.peak = state.peak.max(state.entries.len());
        }
        tree.process.as_mut().expect("new tree").registration = Some(Registration {
            roster: shared.clone(),
            token,
        });
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "/Users/Shared/nexbot-drill";
    fn pi(pid: u32) -> Child {
        Child {
            pid,
            kind: Kind::Chat,
            argv: vec![
                format!("{BASE}/node/bin/node"),
                format!("{BASE}/current/server/core-rust/pi-runner/index.ts"),
            ],
        }
    }
    #[test]
    fn generations_distinguish_reused_pids_and_reaping_is_never_empty() {
        let state = Arc::new(Mutex::new(Roster::default()));
        let register = |pid| {
            let mut s = state.lock().unwrap();
            let token = s.advance().unwrap();
            s.entries.insert(token, Some(pi(pid)));
            Registration {
                roster: state.clone(),
                token,
            }
        };
        let id = std::process::id() + 1;
        let first = register(id);
        let (gen1, w) = state.lock().unwrap().sample(BASE).unwrap();
        assert_eq!(w.unwrap().children, [pi(id)]);
        first.retiring();
        assert!(state.lock().unwrap().sample(BASE).is_err());
        let next = register(id);
        assert!(state.lock().unwrap().sample(BASE).is_err());
        drop(first);
        let (gen2, w) = state.lock().unwrap().sample(BASE).unwrap();
        assert_ne!(gen1, gen2);
        assert_eq!(w.unwrap().children, [pi(id)]);
        drop(next);
        assert!(state.lock().unwrap().sample(BASE).unwrap().1.is_none());
        let missing = register(id);
        missing.lost();
        drop(missing);
        assert!(state.lock().unwrap().sample(BASE).is_err());
    }
}
