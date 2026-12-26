//! Append-only protection records live outside the release and PG snapshot.
//! A record without a PG commit is still a denial after restart.
use super::*;
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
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
    repair: Option<u64>,
    #[cfg(test)]
    fail_next: bool,
}
pub struct ProtectionLog {
    cut: Uuid,
    state: Arc<Lock<State>>,
}
fn event(cut: Uuid, action: &str, object: &str, version: i64) -> String {
    hash(&format!("{cut}/{action}/{object}/{version}"))
}
impl ProtectionLog {
    /// Repair an incomplete last frame under exclusive lock. Reject middle
    /// corruption, bad checksums, links and shared files.
    pub fn open(dir: &Path, cut: Uuid) -> Result<Self> {
        let io = |_| CoreError::Busy;
        let meta = dir.symlink_metadata().map_err(io)?;
        if !dir.is_absolute() || !meta.is_dir() || cut.is_nil() {
            return Err(CoreError::Invalid);
        }
        let path = dir.join(format!("identity-{cut}.log"));
        let mut options = OpenOptions::new();
        // FILE_APPEND_DATA alone does not allow SetEndOfFile on Windows.
        options.read(true).write(true).create(true).truncate(false);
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
            let start = file.stream_position().map_err(io)? - 1;
            let available = file.metadata().map_err(io)?.len() - start;
            if available < 4 {
                truncate_tail(&mut file, start)?;
                break;
            }
            file.read_exact(&mut len[1..]).map_err(io)?;
            let n = u32::from_be_bytes(len) as usize;
            if !(1..=4096).contains(&n) {
                return Err(CoreError::Invalid);
            }
            if available < n as u64 + 36 {
                // Don't mistake a corrupted length followed by a complete
                // record for a torn final write.
                let mut tail = Vec::new();
                file.read_to_end(&mut tail).map_err(io)?;
                if (0..tail.len().saturating_sub(36)).any(|i| valid_frame(&tail[i..])) {
                    return Err(CoreError::Invalid);
                }
                truncate_tail(&mut file, start)?;
                break;
            }
            let mut data = vec![0; n];
            let mut digest = [0; 32];
            file.read_exact(&mut data).map_err(io)?;
            file.read_exact(&mut digest).map_err(io)?;
            if digest != sha(&data) {
                return Err(CoreError::Invalid);
            }
            let r: Record = serde_json::from_slice(&data).map_err(|_| CoreError::Invalid)?;
            if r.cut_id != cut || r.event_id != event(cut, &r.action, &r.object, r.version) {
                return Err(CoreError::Invalid);
            }
            if events.insert(r.event_id.clone()) {
                apply(&mut denied, r)?;
            }
        }
        Ok(Self {
            cut,
            state: Arc::new(Lock::new(State {
                file: Some(file),
                events,
                denied,
                repair: None,
                #[cfg(test)]
                fail_next: false,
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
                repair: None,
                fail_next: false,
            })),
        }
    }
    pub(super) fn cut_id(&self) -> Uuid {
        self.cut
    }
    pub(super) fn check(&self, object: &str) -> Result<()> {
        let state = self.state.lock().map_err(|_| CoreError::Busy)?;
        if state.denied.contains(object) {
            return Err(if Uuid::parse_str(object).is_ok() {
                CoreError::Busy
            } else {
                CoreError::Unauthorized
            });
        }
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn fail_once(&self) {
        self.state.lock().unwrap().fail_next = true;
    }
    pub(super) async fn protect(&self, changes: Vec<(String, String, i64)>) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let cut = self.cut;
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = state.lock().map_err(|_| CoreError::Busy)?;
            if let Some(offset) = state.repair {
                let file = state.file.as_ref().ok_or(CoreError::Busy)?;
                file.set_len(offset)
                    .and_then(|_| file.sync_all())
                    .map_err(|_| CoreError::Busy)?;
                state.repair = None;
            }
            let mut records = Vec::new();
            let mut batch = Vec::new();
            let mut unique = HashSet::new();
            for (action, object, version) in changes {
                let event_id = event(cut, &action, &object, version);
                if state.events.contains(&event_id) || !unique.insert(event_id.clone()) {
                    continue;
                }
                let record = Record {
                    cut_id: cut,
                    event_id,
                    action,
                    object,
                    version,
                };
                let bytes = serde_json::to_vec(&record).map_err(|_| CoreError::Internal)?;
                if bytes.len() > 4096 {
                    return Err(CoreError::Invalid);
                }
                batch.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                batch.extend_from_slice(&bytes);
                batch.extend_from_slice(&sha(&bytes));
                records.push(record);
            }
            if batch.is_empty() {
                return Ok(());
            }
            #[cfg(test)]
            let fail = std::mem::take(&mut state.fail_next);
            #[cfg(not(test))]
            let fail = false;
            if fail && state.file.is_none() {
                return Err(CoreError::Busy);
            }
            if let Some(file) = &mut state.file {
                let before = file
                    .seek(std::io::SeekFrom::End(0))
                    .map_err(|_| CoreError::Busy)?;
                let written = if fail {
                    file.write_all(&batch[..batch.len() / 2])
                        .and(Err(std::io::Error::other("test")))
                } else {
                    file.write_all(&batch).and_then(|_| file.sync_all())
                };
                if written.is_err() {
                    if file.set_len(before).and_then(|_| file.sync_all()).is_err() {
                        state.repair = Some(before)
                    }
                    return Err(CoreError::Busy);
                }
            } else if fail {
                return Err(CoreError::Busy);
            }
            for r in records {
                state.events.insert(r.event_id.clone());
                apply(&mut state.denied, r)?;
            }
            Ok(())
        })
        .await
        .map_err(|_| CoreError::Busy)?
    }
}
impl Gateway {
    // Issuing a login can evict the previous instance of the same device.
    // Like rotation, that eviction must never precede a failed PG commit.
    pub(super) async fn commit_login(&self, mut tx: PgWrite, digest: &str) -> Result<()> {
        let log = &self.bindings.protection;
        if tx.fence().cut_id() != log.cut {
            return Err(CoreError::StaleFence);
        }
        let changes = tx.protections().await?;
        for (kind, key, version) in &changes {
            if kind != "session" {
                return Err(CoreError::Invalid);
            }
            let reference =
                serde_json::to_string(&(key, version)).map_err(|_| CoreError::Internal)?;
            tx.queue_identity("rotation_log", &reference).await?;
        }
        self.fault(10)?;
        if tx.commit().await.is_err()
            && self
                .read()
                .await?
                .primary(Some(digest), None)
                .await?
                .is_none()
        {
            return Err(CoreError::Busy);
        }
        let _ = log.protect(changes).await;
        Ok(())
    }
    pub(super) async fn protected_commit(&self, mut tx: PgWrite) -> Result<()> {
        let log = &self.bindings.protection;
        if tx.fence().cut_id() != log.cut {
            return Err(CoreError::StaleFence);
        }
        self.fault(10)?;
        log.protect(tx.protections().await?).await?;
        self.fault(11)?;
        tx.commit().await?;
        self.fault(12)?;
        Ok(())
    }
}
fn apply(denied: &mut HashSet<String>, record: Record) -> Result<()> {
    match record.action.as_str() {
        "session" | "isolate" | "deleted" => {
            denied.insert(record.object);
        }
        _ => return Err(CoreError::Invalid),
    }
    Ok(())
}
fn valid_frame(bytes: &[u8]) -> bool {
    let Some(len) = bytes
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_be_bytes)
    else {
        return false;
    };
    let end = len as usize + 4;
    len <= 4096 && bytes.len() >= end + 32 && bytes[end..end + 32] == sha(&bytes[4..end])
}
fn truncate_tail(file: &mut File, start: u64) -> Result<()> {
    file.set_len(start)
        .and_then(|_| file.sync_all())
        .map_err(|_| CoreError::Busy)?;
    eprintln!("WARN: truncated incomplete final identity protection record");
    Ok(())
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
        let log = ProtectionLog::open(&dir, cut).unwrap();
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        let next = hash("next");
        let before = std::fs::metadata(&path).unwrap().len();
        log.fail_once();
        let changes = vec![("session".to_owned(), next.clone(), 1)];
        assert_eq!(log.protect(changes.clone()).await, Err(CoreError::Busy));
        assert_eq!(before, std::fs::metadata(&path).unwrap().len());
        assert!(log.check(&next).is_ok());
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        log.protect(changes).await.unwrap();
        assert_eq!(log.check(&next), Err(CoreError::Unauthorized));
        drop(log);
        let mut bad = std::fs::read(&path).unwrap();
        bad[6] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(ProtectionLog::open(&dir, cut).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
