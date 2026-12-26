//! Append-only protection records live outside the release and PG snapshot.
//! A record without a PG commit is still a denial after restart.
use super::*;
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::Mutex as Lock,
};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    cut_id: Uuid,
    event_id: String,
    action: String,
    object: String,
    version: i64,
}
struct State {
    file: Option<File>,
    events: HashSet<String>,
    denied: HashSet<String>,
    failed: bool,
}
pub struct ProtectionLog {
    cut: Uuid,
    state: Arc<Lock<State>>,
}
fn event(cut: Uuid, action: &str, object: &str, version: i64) -> String {
    hash(&format!("{cut}/{action}/{object}/{version}"))
}
impl ProtectionLog {
    /// The controller supplies the per-cut private directory. Refuse damaged
    /// tails, links and shared files instead of silently dropping revocations.
    pub fn open(dir: &Path, cut: Uuid) -> Result<Self> {
        let io = |_| CoreError::Busy;
        let meta = dir.symlink_metadata().map_err(io)?;
        if !dir.is_absolute() || !meta.is_dir() || cut.is_nil() {
            return Err(CoreError::Invalid);
        }
        let path = dir.join(format!("identity-{cut}.log"));
        let mut options = OpenOptions::new();
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(CoreError::Forbidden);
            }
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            return Err(CoreError::Forbidden);
        }
        let mut file = options.open(path).map_err(io)?;
        file.try_lock().map_err(|_| CoreError::Busy)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let m = file.metadata().map_err(io)?;
            if m.permissions().mode() & 0o077 != 0 || m.nlink() != 1 {
                return Err(CoreError::Forbidden);
            }
            File::open(dir).and_then(|f| f.sync_all()).map_err(io)?;
        }
        let mut events = HashSet::new();
        let mut denied = HashSet::new();
        let mut len = [0u8; 4];
        while file.read(&mut len[..1]).map_err(io)? != 0 {
            file.read_exact(&mut len[1..]).map_err(io)?;
            let n = u32::from_be_bytes(len) as usize;
            if n > 4096 {
                return Err(CoreError::Invalid);
            }
            let mut data = vec![0; n];
            let mut digest = [0u8; 32];
            file.read_exact(&mut data).map_err(io)?;
            file.read_exact(&mut digest).map_err(io)?;
            if digest != sha(&data) {
                return Err(CoreError::Invalid);
            }
            let r: Record = serde_json::from_slice(&data).map_err(|_| CoreError::Invalid)?;
            if r.cut_id != cut || r.event_id != event(cut, &r.action, &r.object, r.version) {
                return Err(CoreError::Invalid);
            }
            events.insert(r.event_id);
            denied.insert(r.object);
        }
        Ok(Self {
            cut,
            state: Arc::new(Lock::new(State {
                file: Some(file),
                events,
                denied,
                failed: false,
            })),
        })
    }
    #[cfg(test)]
    pub(super) fn memory(cut: Uuid) -> Self {
        Self {
            cut,
            state: Arc::new(Lock::new(State {
                file: None,
                events: HashSet::new(),
                denied: HashSet::new(),
                failed: false,
            })),
        }
    }
    pub(super) fn check(&self, object: &str) -> Result<()> {
        let state = self.state.lock().map_err(|_| CoreError::Busy)?;
        if state.failed {
            return Err(CoreError::Busy);
        }
        if state.denied.contains(object) {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
    async fn protect(&self, changes: Vec<(String, String, i64)>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let cut = self.cut;
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = state.lock().map_err(|_| CoreError::Busy)?;
            if state.failed {
                return Err(CoreError::Busy);
            }
            state.failed = true;
            for (action, object, version) in changes {
                let event_id = event(cut, &action, &object, version);
                if !state.events.insert(event_id.clone()) {
                    continue;
                }
                state.denied.insert(object.clone());
                let bytes = serde_json::to_vec(&Record {
                    cut_id: cut,
                    event_id,
                    action,
                    object,
                    version,
                })
                .map_err(|_| CoreError::Internal)?;
                if let Some(file) = &mut state.file {
                    file.write_all(&(bytes.len() as u32).to_be_bytes())
                        .and_then(|_| file.write_all(&bytes))
                        .and_then(|_| file.write_all(&sha(&bytes)))
                        .map_err(|_| CoreError::Busy)?;
                }
            }
            if let Some(file) = &state.file {
                file.sync_all().map_err(|_| CoreError::Busy)?
            }
            state.failed = false;
            Ok(())
        })
        .await
        .map_err(|_| CoreError::Busy)?
    }
}
impl Gateway {
    pub(super) async fn protected_commit(&self, mut tx: PgWrite) -> Result<()> {
        let log = &self.bindings.protection;
        if tx.fence().cut_id() != log.cut {
            return Err(CoreError::StaleFence);
        }
        log.protect(tx.protections().await?).await?;
        tx.commit().await?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn a_protection_without_a_commit_survives_restart() {
        let dir = std::env::temp_dir().join(format!("d02-{}", Uuid::new_v4()));
        let cut = Uuid::new_v4();
        let builder = &mut std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let log = ProtectionLog::open(&dir, cut).unwrap();
        let value = hash("synthetic");
        log.protect(vec![("session".into(), value.clone(), 1)])
            .await
            .unwrap();
        drop(log);
        let log = ProtectionLog::open(&dir, cut).unwrap();
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        drop(log);
        let path = dir.join(format!("identity-{cut}.log"));
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[1])
            .unwrap();
        assert!(ProtectionLog::open(&dir, cut).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
