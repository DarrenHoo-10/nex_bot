//! Sync-before-commit protection for the edge and workspace writers.
//! A frame is an intent. The matching PG row proves business commit.
#[cfg(test)]
mod verification;
use super::*;
use crate::{WriteTx, events::Committed};
use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex as Lock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Session,
    Isolate,
    Deleted,
    SessionReplacement,
    BotDelete,
    BotArchive,
    BotMemoryReset,
    TopicForget,
    MessageForget,
}
impl Action {
    pub fn edge(self) -> bool {
        matches!(
            self,
            Self::Session | Self::SessionReplacement | Self::Isolate | Self::Deleted
        )
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Isolate => "isolate",
            Self::Deleted => "deleted",
            Self::SessionReplacement => "session_replacement",
            Self::BotDelete => "bot_delete",
            Self::BotArchive => "bot_archive",
            Self::BotMemoryReset => "bot_memory_reset",
            Self::TopicForget => "topic_forget",
            Self::MessageForget => "message_forget",
        }
    }
}
#[derive(Clone)]
pub struct Protection {
    pub action: Action,
    pub object: String,
    pub version: i64,
}
impl Protection {
    pub fn new(action: Action, object: impl Into<String>, version: i64) -> Self {
        Self {
            action,
            object: object.into(),
            version,
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub cut_id: Uuid,
    pub event_id: String,
    #[serde(default)]
    pub wid: Option<Uuid>,
    #[serde(default)]
    pub operation_id: Option<String>,
    pub action: Action,
    pub object: String,
    pub version: i64,
}
fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 512 && !id.chars().any(char::is_control)
}
impl Record {
    fn digest(&self) -> Result<String> {
        if self.cut_id.is_nil() || !valid_id(&self.object) || self.version < 1 {
            return Err(CoreError::Invalid);
        }
        match self.action {
            Action::Session | Action::SessionReplacement
                if self.object.len() != 64
                    || !self
                        .object
                        .bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
            {
                return Err(CoreError::Invalid);
            }
            Action::Isolate | Action::Deleted if Uuid::parse_str(&self.object).is_err() => {
                return Err(CoreError::Invalid);
            }
            _ => {}
        }
        match (&self.wid, &self.operation_id) {
            (None, None)
                if matches!(
                    self.action,
                    Action::Session | Action::Isolate | Action::Deleted
                ) =>
            {
                Ok(hash(&format!(
                    "{}/{}/{}/{}",
                    self.cut_id,
                    self.action.name(),
                    self.object,
                    self.version
                )))
            }
            (Some(wid), Some(op)) if !wid.is_nil() && valid_id(op) => Ok(hash(
                &serde_json::to_string(&(
                    self.cut_id,
                    wid,
                    op,
                    self.action,
                    &self.object,
                    self.version,
                ))
                .map_err(|_| CoreError::Invalid)?,
            )),
            _ => Err(CoreError::Invalid),
        }
    }
    fn deny(&self, denied: &mut HashSet<String>) {
        if matches!(
            self.action,
            Action::Session | Action::Isolate | Action::Deleted
        ) {
            denied.insert(self.object.clone());
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tail {
    Complete,
    Incomplete(u64),
}
/// Invoke the visitor once per verified frame. An incomplete final frame
/// cannot invalidate prior visits. Any other corruption is a hard error.
pub fn scan(
    file: &mut File,
    cut: Uuid,
    mut visit: impl FnMut(Record) -> Result<()>,
) -> Result<Tail> {
    let io = |_| CoreError::Busy;
    file.rewind().map_err(io)?;
    let total = file.metadata().map_err(io)?.len();
    let mut start = 0;
    while start < total {
        let available = total - start;
        if available < 4 {
            return Ok(Tail::Incomplete(start));
        }
        let mut len = [0; 4];
        file.read_exact(&mut len).map_err(io)?;
        let n = u32::from_be_bytes(len) as usize;
        if n == 0 {
            let mut remaining = available - 4;
            let mut zeros = [0u8; 4096];
            while remaining > 0 {
                let size = remaining.min(zeros.len() as u64) as usize;
                file.read_exact(&mut zeros[..size]).map_err(io)?;
                if zeros[..size].iter().any(|&b| b != 0) {
                    return Err(CoreError::Invalid);
                }
                remaining -= size as u64;
            }
            return Ok(Tail::Incomplete(start));
        }
        if !(1..=4096).contains(&n) {
            return Err(CoreError::Invalid);
        }
        if available < n as u64 + 36 {
            let mut tail = Vec::new();
            file.take(4096 + 32).read_to_end(&mut tail).map_err(io)?;
            if (0..tail.len().saturating_sub(36)).any(|i| valid_frame(&tail[i..])) {
                return Err(CoreError::Invalid);
            }
            return Ok(Tail::Incomplete(start));
        }
        let mut bytes = vec![0; n];
        let mut digest = [0; 32];
        file.read_exact(&mut bytes).map_err(io)?;
        file.read_exact(&mut digest).map_err(io)?;
        if digest != sha(&bytes) {
            return Err(CoreError::Invalid);
        }
        let r: Record = serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)?;
        if r.cut_id != cut || r.digest()? != r.event_id {
            return Err(CoreError::Invalid);
        }
        visit(r)?;
        start += n as u64 + 36;
    }
    Ok(Tail::Complete)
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
    (1..=4096).contains(&len)
        && bytes.len() >= end + 32
        && bytes[end..end + 32] == sha(&bytes[4..end])
}
#[derive(Default)]
struct State {
    events: HashSet<String>,
    operations: HashMap<(Uuid, String), Vec<Record>>,
    denied: HashSet<String>,
}
#[derive(Default)]
struct Journal {
    pending: Option<PathBuf>,
    file: Option<File>,
    repair: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    fail_next: bool,
}
impl State {
    fn index(&mut self, record: Record) {
        if !self.events.insert(record.event_id.clone()) {
            return;
        }
        record.deny(&mut self.denied);
        if let (Some(wid), Some(id)) = (record.wid, record.operation_id.as_ref()) {
            self.operations
                .entry((wid, id.clone()))
                .or_default()
                .push(record);
        }
    }
}
#[derive(Clone)]
pub struct ProtectionLog {
    cut: Uuid,
    workspace: Option<Uuid>,
    wid: Uuid,
    read_only: bool,
    tail: Tail,
    state: Arc<Lock<State>>,
    journal: Arc<Lock<Journal>>,
}
impl ProtectionLog {
    pub fn path(dir: &Path, cut: Uuid, workspace: Option<Uuid>) -> PathBuf {
        dir.join(match workspace {
            None => format!("identity-{cut}.log"),
            Some(w) => format!("workspace-{cut}-{w}.log"),
        })
    }
    /// Validate an existing log without creating or repairing it. The
    /// application must activate the shared writer only after PG admission.
    pub fn prepare_edge(dir: &Path, cut: Uuid, edge_wid: Uuid) -> Result<Self> {
        Self::prepare(dir, cut, edge_wid, None)
    }
    pub fn prepare_workspace(dir: &Path, cut: Uuid, wid: Uuid) -> Result<Self> {
        Self::prepare(dir, cut, wid, Some(wid))
    }
    fn prepare(dir: &Path, cut: Uuid, wid: Uuid, workspace: Option<Uuid>) -> Result<Self> {
        if !dir.is_absolute() || cut.is_nil() || wid.is_nil() {
            return Err(CoreError::Invalid);
        }
        let meta = dir.symlink_metadata().map_err(|_| CoreError::Busy)?;
        if !meta.is_dir() {
            return Err(CoreError::Forbidden);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(CoreError::Forbidden);
            }
        }
        let (tail, state) = match Self::path(dir, cut, workspace).symlink_metadata() {
            Ok(_) => {
                let log = Self::open_scoped(dir, cut, wid, workspace, false)?;
                (log.tail, log.state)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Tail::Complete, Default::default())
            }
            Err(_) => return Err(CoreError::Busy),
        };
        Ok(Self {
            cut,
            workspace,
            wid,
            read_only: false,
            tail,
            state,
            journal: Arc::new(Lock::new(Journal {
                pending: Some(dir.to_owned()),
                ..Default::default()
            })),
        })
    }
    /// Re-scan under the exclusive file lock. A previous writer might have
    /// appended records between the read-only validation and lease acquisition.
    pub fn activate(&self) -> Result<()> {
        if self.read_only {
            return Err(CoreError::Forbidden);
        }
        let mut journal = self.journal.lock().map_err(|_| CoreError::Busy)?;
        let Some(dir) = &journal.pending else {
            return Ok(());
        };
        let writer = Self::open_scoped(dir, self.cut, self.wid, self.workspace, true)?;
        let mut state = self.state.lock().map_err(|_| CoreError::Busy)?;
        *state = std::mem::take(&mut *writer.state.lock().map_err(|_| CoreError::Busy)?);
        *journal = std::mem::take(&mut *writer.journal.lock().map_err(|_| CoreError::Busy)?);
        Ok(())
    }

    pub fn open(dir: &Path, cut: Uuid, edge_wid: Uuid) -> Result<Self> {
        Self::open_scoped(dir, cut, edge_wid, None, true)
    }
    pub fn open_workspace(dir: &Path, cut: Uuid, wid: Uuid) -> Result<Self> {
        Self::open_scoped(dir, cut, wid, Some(wid), true)
    }
    /// Read-only W verification. An edge caller must supply the edge wid
    /// through open_existing_edge. Never infer scope from a journal.
    pub fn open_existing(dir: &Path, cut: Uuid, workspace: Option<Uuid>) -> Result<Self> {
        Self::open_scoped(
            dir,
            cut,
            workspace.ok_or(CoreError::Invalid)?,
            workspace,
            false,
        )
    }
    pub fn open_existing_edge(dir: &Path, cut: Uuid, edge_wid: Uuid) -> Result<Self> {
        Self::open_scoped(dir, cut, edge_wid, None, false)
    }
    pub fn tail(&self) -> Tail {
        self.tail
    }
    fn open_scoped(
        dir: &Path,
        cut: Uuid,
        wid: Uuid,
        workspace: Option<Uuid>,
        create: bool,
    ) -> Result<Self> {
        let io = |_| CoreError::Busy;
        let meta = dir.symlink_metadata().map_err(io)?;
        if !dir.is_absolute() || !meta.is_dir() || cut.is_nil() || wid.is_nil() {
            return Err(CoreError::Invalid);
        }
        let path = Self::path(dir, cut, workspace);
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(create)
            .create(create)
            .truncate(false);
        #[cfg(unix)]
        let directory = {
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(CoreError::Forbidden);
            }
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            let directory = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(dir)
                .map_err(io)?;
            let opened = directory.metadata().map_err(io)?;
            if !opened.is_dir()
                || opened.mode() & 0o077 != 0
                || opened.dev() != meta.dev()
                || opened.ino() != meta.ino()
            {
                return Err(CoreError::Forbidden);
            }
            directory
        };
        if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
            return Err(CoreError::Forbidden);
        }
        let mut file = options.open(path).map_err(io)?;
        let m = file.metadata().map_err(io)?;
        if !m.is_file() {
            return Err(CoreError::Forbidden);
        }
        if create {
            file.try_lock()
        } else {
            file.try_lock_shared()
        }
        .map_err(|_| CoreError::Busy)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if m.permissions().mode() & 0o077 != 0 || m.nlink() != 1 {
                return Err(CoreError::Forbidden);
            }
            if create {
                directory.sync_all().map_err(io)?;
            }
        }
        let mut state = State::default();
        let tail = scan(&mut file, cut, |r| {
            // Legacy edge records lack both identifiers. Keep their deny
            // entries, but never infer a negative commit from such a frame.
            if r.action.edge() != workspace.is_none()
                || r.wid.is_some_and(|id| id != wid)
                || workspace.is_some() && r.wid.is_none()
            {
                return Err(CoreError::Invalid);
            }
            state.index(r);
            Ok(())
        })?;
        if create && let Tail::Incomplete(offset) = tail {
            file.set_len(offset)
                .and_then(|_| file.sync_all())
                .map_err(io)?;
            eprintln!("WARN: truncated incomplete final protection record");
        }
        if create {
            file.sync_all().map_err(io)?;
        }
        Ok(Self {
            cut,
            wid,
            read_only: !create,
            tail,
            workspace,
            state: Arc::new(Lock::new(state)),
            journal: Arc::new(Lock::new(Journal {
                file: Some(file),
                ..Default::default()
            })),
        })
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn memory(cut: Uuid, wid: Uuid) -> Self {
        Self {
            cut,
            wid,
            read_only: false,
            tail: Tail::Complete,
            workspace: None,
            state: Default::default(),
            journal: Default::default(),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn fail_once(&self) {
        self.journal.lock().unwrap().fail_next = true;
    }
    pub fn cut_id(&self) -> Uuid {
        self.cut
    }
    pub fn is_edge_writer(&self, wid: Uuid) -> bool {
        !self.read_only && self.workspace.is_none() && self.wid == wid && !wid.is_nil()
    }
    /// Durable intents, including operations that crashed before PG commit.
    /// Absence of a receipt while PG is offline is not proof of deletion.
    pub fn operation(&self, wid: Uuid, operation_id: &str) -> Result<Vec<Record>> {
        if self.wid != wid {
            return Err(CoreError::Forbidden);
        }
        if wid.is_nil() || !valid_id(operation_id) {
            return Err(CoreError::Invalid);
        }
        let state = self.state.lock().map_err(|_| CoreError::Busy)?;
        Ok(state
            .operations
            .get(&(wid, operation_id.to_owned()))
            .cloned()
            .unwrap_or_default())
    }
    pub fn check(&self, object: &str) -> Result<()> {
        if self
            .state
            .lock()
            .map_err(|_| CoreError::Busy)?
            .denied
            .contains(object)
        {
            return Err(if Uuid::parse_str(object).is_ok() {
                CoreError::Busy
            } else {
                CoreError::Unauthorized
            });
        }
        Ok(())
    }
    pub fn confirm_replacement(&self, digest: &str) -> Result<()> {
        self.state
            .lock()
            .map_err(|_| CoreError::Busy)?
            .denied
            .insert(digest.into());
        Ok(())
    }
    fn records(&self, wid: Uuid, operation: &str, changes: Vec<Protection>) -> Result<Vec<Record>> {
        if self.read_only || self.wid != wid || !valid_id(operation) {
            return Err(CoreError::Invalid);
        }
        let mut unique = HashSet::new();
        let mut records = Vec::new();
        for x in changes {
            if x.action.edge() != self.workspace.is_none() {
                return Err(CoreError::Forbidden);
            }
            let mut r = Record {
                cut_id: self.cut,
                wid: Some(wid),
                operation_id: Some(operation.into()),
                event_id: String::new(),
                action: x.action,
                object: x.object,
                version: x.version,
            };
            r.event_id = r.digest()?;
            if unique.insert(r.event_id.clone()) {
                records.push(r)
            }
        }
        Ok(records)
    }
    async fn append(&self, records: Vec<Record>) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let index = self.state.clone();
        let journal = self.journal.clone();
        tokio::task::spawn_blocking(move || {
            // Serialize file appends, but keep lookups and unrelated session
            // checks independent of disk latency. Publish only after sync.
            let mut state = journal.lock().map_err(|_| CoreError::Busy)?;
            if state.pending.is_some() {
                return Err(CoreError::Busy);
            }
            if let Some(offset) = state.repair {
                let file = state.file.as_ref().ok_or(CoreError::Busy)?;
                file.set_len(offset)
                    .and_then(|_| file.sync_all())
                    .map_err(|_| CoreError::Busy)?;
                state.repair = None;
            }
            let mut batch = Vec::new();
            for r in &records {
                if index
                    .lock()
                    .map_err(|_| CoreError::Busy)?
                    .events
                    .contains(&r.event_id)
                {
                    continue;
                }
                let bytes = serde_json::to_vec(&r).map_err(|_| CoreError::Internal)?;
                if bytes.len() > 4096 {
                    return Err(CoreError::Invalid);
                }
                batch.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
                batch.extend_from_slice(&bytes);
                batch.extend_from_slice(&sha(&bytes));
            }
            if batch.is_empty() {
                return Ok(());
            }
            #[cfg(any(test, feature = "test-support"))]
            let fail = std::mem::take(&mut state.fail_next);
            #[cfg(not(any(test, feature = "test-support")))]
            let fail = false;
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
            let mut index = index.lock().map_err(|_| CoreError::Busy)?;
            for r in records {
                index.index(r);
            }
            Ok(())
        })
        .await
        .map_err(|_| CoreError::Busy)?
    }
}
/// Missing evidence is conclusive only in a frozen, matching cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitStatus {
    Committed,
    NotCommitted,
    Unverifiable,
}
impl ProtectionLog {
    async fn sealed(
        &self,
        conn: &mut sqlx::PgConnection,
        operation: &str,
        ids: &[&str],
    ) -> Result<HashSet<String>> {
        let table = if self.workspace.is_some() {
            "app.protection_commit"
        } else {
            "control.protection_commit"
        };
        let query = format!(
            "SELECT event_id FROM {table} WHERE wid=app.current_wid() AND cut_id=$1
            AND operation_id=$2 AND sealed AND event_id=ANY($3)"
        );
        Ok(sqlx::query_scalar(&query)
            .bind(self.cut)
            .bind(operation)
            .bind(ids)
            .fetch_all(conn)
            .await
            .map_err(db_error)?
            .into_iter()
            .collect())
    }

    /// Use the pinned runtime/edge pool. Active PgRead leases cannot be
    /// acquired after freeze. Read authority and seals in one MVCC snapshot.
    pub async fn reconcile(&self, pool: &sqlx::PgPool, record: &Record) -> CommitStatus {
        self.verify_record(pool, record)
            .await
            .unwrap_or(CommitStatus::Unverifiable)
    }

    async fn verify_record(&self, pool: &sqlx::PgPool, record: &Record) -> Result<CommitStatus> {
        let op = record.operation_id.as_deref().ok_or(CoreError::Invalid)?;
        if record.wid != Some(self.wid)
            || record.cut_id != self.cut
            || record.action.edge() != self.workspace.is_none()
            || record.digest()? != record.event_id
            || !self
                .state
                .lock()
                .map_err(|_| CoreError::Busy)?
                .events
                .contains(&record.event_id)
        {
            return Err(CoreError::Invalid);
        }
        let mut tx = pool.begin().await.map_err(db_error)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        sqlx::query("SELECT set_config('app.wid',$1,true),set_config('statement_timeout','2s',true),set_config('lock_timeout','200ms',true)")
            .bind(self.wid.to_string()).execute(&mut *tx).await.map_err(db_error)?;
        let (allowed,frozen):(bool,bool)=sqlx::query_as("SELECT control.allowed(app.current_wid(),ARRAY[$1::text]),control.protection_frozen($2)")
            .bind(if record.action.edge(){"edge"}else{"runtime"}).bind(self.cut)
            .fetch_one(&mut *tx).await.map_err(db_error)?;
        if !allowed {
            return Err(CoreError::Forbidden);
        }
        let sealed = self
            .sealed(&mut tx, op, &[record.event_id.as_str()])
            .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(if sealed.contains(&record.event_id) {
            CommitStatus::Committed
        } else if frozen {
            CommitStatus::NotCommitted
        } else {
            CommitStatus::Unverifiable
        })
    }
}
impl crate::postgres::PgRead {
    /// Only return durable records with a matching committed seal in this
    /// workspace and cut. A database failure remains an error.
    pub async fn committed_protections(
        &mut self,
        log: &ProtectionLog,
        operation_id: &str,
    ) -> Result<Vec<Record>> {
        let mut records = log.operation(self.context().wid(), operation_id)?;
        let ids: Vec<_> = records.iter().map(|r| r.event_id.as_str()).collect();
        let sealed = log.sealed(self.connection(), operation_id, &ids).await?;
        records.retain(|record| sealed.contains(&record.event_id));
        Ok(records)
    }
}
impl PgWrite {
    /// Call in the same transaction as the mutation. A deferred constraint
    /// prevents commit of an unsealed intent even if the caller ignores I/O failure.
    pub async fn protect_changes(
        &mut self,
        log: &ProtectionLog,
        operation: &str,
        changes: Vec<Protection>,
    ) -> Result<()> {
        let wid = self.context().wid();
        if self.fence().cut_id() != log.cut {
            return Err(CoreError::StaleFence);
        }
        let records = log.records(wid, operation, changes)?;
        if records.is_empty() {
            return Ok(());
        }
        let table = if log.workspace.is_none() {
            "control.protection_commit"
        } else {
            "app.protection_commit"
        };
        let ids: Vec<_> = records.iter().map(|r| r.event_id.clone()).collect();
        sqlx::query(&format!("INSERT INTO {table}(wid,cut_id,operation_id,event_id) SELECT $1,$2,$3,unnest($4::text[]) ON CONFLICT DO NOTHING"))
            .bind(wid).bind(log.cut).bind(operation).bind(&ids).execute(self.connection()).await.map_err(db_error)?;
        log.append(records).await?;
        sqlx::query(&format!("UPDATE {table} SET sealed=true WHERE wid=$1 AND cut_id=$2 AND event_id=ANY($3) AND NOT sealed"))
            .bind(wid).bind(log.cut).bind(&ids).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn commit_protected(
        mut self,
        log: &ProtectionLog,
        operation: &str,
        changes: Vec<Protection>,
    ) -> Result<Committed> {
        self.protect_changes(log, operation, changes).await?;
        self.commit().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lookups_do_not_wait_on_the_append_lock() {
        let wid = Uuid::new_v4();
        let log = ProtectionLog::memory(Uuid::new_v4(), wid);
        let _writing = log.journal.lock().unwrap();
        assert!(log.state.try_lock().is_ok());
        assert!(log.check(&hash("other")).is_ok());
        assert!(log.operation(wid, "op").unwrap().is_empty());
    }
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
        let wid = Uuid::new_v4();
        let log = ProtectionLog::open(&dir, cut, wid).unwrap();
        let value = hash("synthetic");
        log.append(
            log.records(
                wid,
                "one",
                vec![Protection::new(Action::Session, &value, 1)],
            )
            .unwrap(),
        )
        .await
        .unwrap();
        drop(log);
        let log = ProtectionLog::open(&dir, cut, wid).unwrap();
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        drop(log);
        let path = dir.join(format!("identity-{cut}.log"));
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[1])
            .unwrap();
        let log = ProtectionLog::open(&dir, cut, wid).unwrap();
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        let next = hash("next");
        let before = std::fs::metadata(&path).unwrap().len();
        log.fail_once();
        let changes = log
            .records(wid, "two", vec![Protection::new(Action::Session, &next, 1)])
            .unwrap();
        assert_eq!(log.append(changes.clone()).await, Err(CoreError::Busy));
        assert_eq!(before, std::fs::metadata(&path).unwrap().len());
        assert!(log.check(&next).is_ok());
        assert_eq!(log.check(&value), Err(CoreError::Unauthorized));
        log.append(changes).await.unwrap();
        assert_eq!(log.check(&next), Err(CoreError::Unauthorized));
        drop(log);
        let mut bad = std::fs::read(&path).unwrap();
        bad[6] ^= 1;
        std::fs::write(&path, bad).unwrap();
        assert!(ProtectionLog::open(&dir, cut, wid).is_err());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

#[cfg(test)]
mod commit_tests {
    use super::*;
    use crate::{
        Store,
        postgres::fixture::{call, isolated},
    };

    #[tokio::test]
    async fn workspace_fsync_fences_commit_and_preserves_independent_scopes() {
        isolated(|db|async move{
            let dir=std::env::temp_dir().join(Uuid::new_v4().to_string());
            let builder=&mut std::fs::DirBuilder::new();
            #[cfg(unix)]{use std::os::unix::fs::DirBuilderExt;builder.mode(0o700);}
            builder.create(&dir).unwrap();
            let public=ProtectionLog::open(&dir,db.cut,db.wid).unwrap();
            let log=ProtectionLog::open_workspace(&dir,db.cut,db.wid).unwrap();
            let store=db.store().await;
            let ctx=crate::test_support::workspace(db.wid,1).0;
            let fence=ctx.claim(&store,&call()).await.unwrap();
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())").await;
            let changes=[Action::BotDelete,Action::BotArchive,Action::BotMemoryReset,Action::TopicForget,Action::MessageForget]
              .map(|a|Protection::new(a,"object-1",1)).to_vec();
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            sqlx::query("INSERT INTO app.users VALUES(app.current_wid(),'undo','active')").execute(tx.connection()).await.unwrap();
            log.fail_once();
            assert_eq!(tx.protect_changes(&log,"op1",changes.clone()).await,Err(CoreError::Busy));
            assert!(tx.commit().await.is_err());
            assert!(log.operation(db.wid,"op1").unwrap().is_empty());
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.users WHERE id='undo'").fetch_one(&db.admin).await.unwrap();
            assert_eq!(n,0);
            let mut tx=store.write(&ctx,&fence).await.unwrap();
            tx.protect_changes(&log,"before-crash",changes.clone()).await.unwrap();
            drop(tx);
            let tx=store.write(&ctx,&fence).await.unwrap();
            tx.commit_protected(&log,"op1",changes).await.unwrap();
            assert!(log.operation(Uuid::new_v4(),"op1").is_err());
            assert_eq!(log.operation(db.wid,"before-crash").unwrap().len(),5);
            let mut read=store.read(&ctx).await.unwrap();
            assert!(read.committed_protections(&log,"before-crash").await.unwrap().is_empty());
            assert_eq!(read.committed_protections(&log,"op1").await.unwrap().len(),5);
            drop(read);
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM app.protection_commit WHERE sealed AND operation_id='op1'").fetch_one(&db.admin).await.unwrap();
            assert_eq!(n,5);
            let aborted:i64=sqlx::query_scalar("SELECT count(*) FROM app.protection_commit WHERE operation_id='before-crash'").fetch_one(&db.admin).await.unwrap();
            assert_eq!(aborted,0);
            let path=ProtectionLog::path(&dir,db.cut,Some(db.wid));
            drop(log);drop(public);
            let reopened=ProtectionLog::open_existing(&dir,db.cut,Some(db.wid)).unwrap();
            assert_eq!(reopened.operation(db.wid,"op1").unwrap().len(),5);
            drop(reopened);
            let mut file=File::open(&path).unwrap();
            let mut objects=Vec::new();
            let tail=scan(&mut file,db.cut,|r|{objects.push(r);Ok(())}).unwrap();
            assert_eq!(tail,Tail::Complete);
            assert_eq!(objects.len(),10);
            assert!(objects.iter().all(|r|r.wid==Some(db.wid)&&r.operation_id.is_some()));
            drop(file);
            std::fs::remove_file(path).unwrap();
            std::fs::remove_file(ProtectionLog::path(&dir,db.cut,None)).unwrap();
            std::fs::remove_dir(dir).unwrap();
        }).await;
    }
}
