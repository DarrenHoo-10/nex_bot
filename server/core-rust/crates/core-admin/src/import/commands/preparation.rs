//! Only import primary stages files. Each attempt starts from the pinned
//! originals, never an interrupted SQLite transaction or an earlier output.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{self, File, OpenOptions},
    io,
};

/// Library and memory each require an empty destination. D04 runs in
/// place on the memory output and never receives a writable original.
#[derive(Clone, Copy)]
pub(super) struct Hooks {
    /// Library, memory and device receipts, in processing order.
    pub versions: (&'static str, &'static str, &'static str),
    #[cfg(test)]
    pub library_override: Option<Library>,
    pub memory: fn(&Connection, &mut Connection, &Secrets, Option<&str>) -> Result<()>,
}

type Library = fn(&Connection, &mut Connection) -> Result<()>;

fn prepare_library(source: &Connection, copy: &mut Connection) -> Result<()> {
    let start = Instant::now();
    let removed = crate::mapping::library::prepare_library_snapshot(source, copy)?;
    eprintln!(
        "prepare table=document_chunk_vectors orphan_rows={removed} elapsed_ms={}",
        start.elapsed().as_millis()
    );
    Ok(())
}

fn prepare_memory(
    source: &Connection,
    copy: &mut Connection,
    secrets: &Secrets,
    journal: Option<&str>,
) -> Result<()> {
    // D27 can seed pending generations for other offline consumers. At cutover
    // only the old Node may replay them. Check before invoking the preparer.
    let entries = privacy::verified_entries(source, Some(secrets), journal)?;
    let start = Instant::now();
    let report = crate::mapping::memory::prepare_memory_snapshot(source, copy, &entries)?;
    eprintln!(
        "prepare domain=D27 rules={} documents={} notes={} memories={} episodes={} vectors={} chunks={} mirrors={} elapsed_ms={}",
        entries.len(),
        report.documents,
        report.notes,
        report.memories,
        report.episodes,
        report.vectors,
        report.chunks,
        report.mirrors,
        start.elapsed().as_millis()
    );
    Ok(())
}

pub(super) const fn versions() -> (&'static str, &'static str, &'static str) {
    ("D26", "D27", "D04")
}

pub(super) const RELEASE: Option<Hooks> = Some(Hooks {
    versions: versions(),
    #[cfg(test)]
    library_override: None,
    memory: prepare_memory,
});

fn fingerprint(parts: &[&str]) -> String {
    let mut digest = Context::new(&SHA256);
    for part in parts {
        let normalized = part.replace("\r\n", "\n");
        digest.update(&(normalized.len() as u64).to_be_bytes());
        digest.update(normalized.as_bytes());
    }
    contract::hex(digest.finish().as_ref())
}

/// Include the SQL applied by D27 and the domain rules it calls. A change
/// to a tombstone, mirror or vector rule invalidates an interrupted batch.
pub(super) fn version() -> &'static str {
    static VERSION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let (library, memory, receipts) = versions();
        fingerprint(&[
            include_str!("preparation.rs"),
            include_str!("approvals.rs"),
            approvals::VERSION,
            include_str!("../privacy.rs"),
            include_str!("../secrets.rs"),
            library,
            include_str!("../../mapping/library/mod.rs"),
            memory,
            include_str!("../../mapping/memory/snapshot.rs"),
            include_str!("../../mapping/memory/withdrawals.sql"),
            include_str!("../../mapping/memory/mod.rs"),
            include_str!("../../../../core-domain/src/domains/memory/types.rs"),
            include_str!("../../../../core-domain/src/domains/memory/decisions.rs"),
            include_str!("../../../../core-domain/src/legacy_digest.rs"),
            receipts,
            include_str!("../../mapping/devices/receipts.rs"),
        ])
    });
    &VERSION
}

#[cfg(test)]
#[test]
fn fingerprint_normalizes_crlf_and_binds_rule_order_and_contents() {
    let initial = fingerprint(&["a\r\n", "b", "c"]);
    assert_eq!(initial, fingerprint(&["a\n", "b", "c"]));
    assert_ne!(initial, fingerprint(&["a\n", "c", "b"]));
    assert_ne!(initial, fingerprint(&["a\n", "b2", "c"]));
    assert_ne!(initial, fingerprint(&["a\nb", "", "c"]));
}

pub(super) fn require(hooks: Option<Hooks>) -> Result<Hooks> {
    if hooks.is_some_and(|h| h.versions != versions()) {
        return Err(Error::BatchConflict);
    }
    hooks.ok_or_else(|| {
        eprintln!("missing primary snapshot preparers");
        Error::Unmapped
    })
}

const JOURNAL: &str = "forget-journal.json";
const DATABASES: [&str; 4] = ["original.db", "library.db", "core.db", "runtime.db"];

fn create(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}
fn copy(from: &Path, to: &Path) -> Result<()> {
    let mut input = source::regular_file(from)?;
    let mut output = create(to)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    Ok(())
}

fn stage_lock(root: &Path) -> Result<File> {
    let path = root.join(".primary-stage.lock");
    // All contenders open the same persistent file, including on first use.
    // Only the lock decides who may touch the staging directory.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let lock = options.open(&path)?;
    contract::private(&path, false)?;
    lock.try_lock().map_err(|err| match err {
        fs::TryLockError::WouldBlock => Error::AlreadyRunning,
        fs::TryLockError::Error(e) => e.into(),
    })?;
    Ok(lock)
}

struct Scratch {
    dir: PathBuf,
    _lock: File,
}
impl Scratch {
    fn open(root: &Path) -> Result<Self> {
        contract::private(root, true)?;
        let lock = stage_lock(root)?;
        let dir = root.join(".primary-stage");
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&dir);
        match created {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        contract::private(&dir, true)?;
        let scratch = Self { dir, _lock: lock };
        scratch.clear()?;
        Ok(scratch)
    }
    fn clear(&self) -> Result<()> {
        // A crashed attempt may have SQLite sidecars. Remove only filenames
        // reserved by this adapter, never recurse or follow links.
        contract::private(&self.dir, true)?;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().ok_or(Error::Source)?;
            if name != JOURNAL
                && !DATABASES.iter().any(|db| {
                    matches!(
                        name.strip_prefix(db),
                        Some("" | "-wal" | "-shm" | "-journal")
                    )
                })
            {
                return Err(Error::Source);
            }
            contract::private(&entry.path(), false)?;
            fs::remove_file(entry.path())?;
        }
        Ok(())
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if self
            .clear()
            .and_then(|_| Ok(fs::remove_dir(&self.dir)?))
            .is_err()
        {
            eprintln!("private snapshot cleanup incomplete");
        }
    }
}

fn transform(
    from: &Path,
    to: &Path,
    process: impl FnOnce(&Connection, &mut Connection) -> Result<()>,
) -> Result<()> {
    let source = source::Source::reader(from)?;
    let file = create(to)?;
    let mut dst = Connection::open_with_flags(
        to,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    dst.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")?;
    process(&source.0, &mut dst)?;
    if !dst.is_autocommit() {
        return Err(Error::Integrity);
    }
    dst.close().map_err(|_| Error::Source)?;
    file.sync_all()?;
    contract::private(to, false)?;
    Ok(())
}

pub(super) struct Prepared {
    pub paths: [PathBuf; 2],
    pub hash: String,
    pub journal: Option<std::sync::Arc<contract::Journal>>,
    scratch: Option<Scratch>,
}

impl Prepared {
    pub fn open(
        r: &Request,
        action: Action,
        inputs: &Inputs,
        hooks: Option<Hooks>,
    ) -> Result<Self> {
        r.verify_files(action, &inputs.paths, inputs.journal.as_deref())?;
        let original = r.source_hash.as_ref().ok_or(Error::Invalid)?;
        if action == Action::Public {
            return Ok(Self {
                paths: inputs.paths.clone(),
                hash: original.clone(),
                scratch: None,
                journal: None,
            });
        }
        if action != Action::Primary {
            return Err(Error::Invalid);
        }
        let hooks = require(hooks)?;
        let scratch = Scratch::open(&r.batch_root)?;
        let dir = &scratch.dir;
        let raw = [dir.join("original.db"), dir.join("runtime.db")];
        for (source, target) in inputs.paths.iter().zip(&raw) {
            copy(source, target)?
        }
        let (copied, files) = contract::source_digest(&raw)?;
        if &copied != original {
            return Err(Error::Integrity);
        }
        let library = dir.join("library.db");
        let paths = [dir.join("core.db"), raw[1].clone()];
        let prepare: Library = prepare_library;
        #[cfg(test)]
        let prepare = hooks.library_override.unwrap_or(prepare);
        transform(&raw[0], &library, prepare)?;
        fs::remove_file(&raw[0])?;
        let journal = inputs.journal.as_deref().map(contract::Journal::content);
        transform(&library, &paths[0], |source, dst| {
            (hooks.memory)(source, dst, &inputs.secrets, journal)?;
            if !dst.is_autocommit() {
                return Err(Error::Integrity);
            }
            receipts::report(crate::mapping::devices::receipts::prepare_receipts(dst)?);
            Ok(())
        })?;
        fs::remove_file(&library)?;
        let (hash, prepared) = contract::source_digest(&paths)?;
        if prepared[1] != files[1] {
            return Err(Error::Integrity);
        }
        Ok(Self {
            journal: inputs.journal.clone(),
            paths,
            hash,
            scratch: Some(scratch),
        })
    }

    // The process may have died between the PG seal and dropping Scratch.
    // Replaying a proof must never run a preparer or reuse those bytes.
    pub fn discard_interrupted(root: &Path) -> Result<()> {
        if root.join(".primary-stage").try_exists()? {
            drop(Scratch::open(root)?);
        }
        Ok(())
    }

    pub fn verify(&self, r: &Request) -> Result<()> {
        if self.scratch.is_some() && contract::source_digest(&self.paths)?.0 != self.hash {
            return Err(Error::Integrity);
        }
        let action = if self.scratch.is_some() {
            Action::Primary
        } else {
            Action::Public
        };
        r.verify_files(action, &r.paths(action), self.journal.as_deref())?;
        Ok(())
    }
}
