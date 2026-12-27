//! Only import primary stages files. Each attempt starts from the pinned
//! originals, never an interrupted SQLite transaction or an earlier output.
use super::*;
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{self, File, OpenOptions},
    io,
};

/// Both domain preparers require an empty destination. The second must
/// receive the first one's output and the authenticated journal, if any.
#[derive(Clone, Copy)]
pub(super) struct Hooks {
    pub library: fn(&Connection, &mut Connection) -> Result<()>,
    pub memory: fn(&Connection, &mut Connection, &Secrets, Option<&Path>) -> Result<()>,
}

// Wire D26 prepare_library_snapshot and D27 prepare_memory_snapshot here
// when their mappings land. Never fall back to importing unfiltered data.
pub(super) const RELEASE: Option<Hooks> = None;

pub(super) fn require(hooks: Option<Hooks>) -> Result<Hooks> {
    hooks.ok_or_else(|| {
        eprintln!("missing snapshot preparers [D26/library, D27/memory]");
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

struct Scratch {
    dir: PathBuf,
    _lock: File,
}
impl Scratch {
    fn open(root: &Path) -> Result<Self> {
        contract::private(root, true)?;
        let lock_path = root.join(".primary-stage.lock");
        let lock = match lock_path.symlink_metadata() {
            Ok(_) => {
                contract::private(&lock_path, false)?;
                source::regular_file(&lock_path)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => create(&lock_path)?,
            Err(e) => return Err(e.into()),
        };
        lock.try_lock().map_err(|_| Error::AlreadyRunning)?;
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
    scratch: Option<Scratch>,
}

impl Prepared {
    pub fn open(
        r: &Request,
        action: Action,
        inputs: &Inputs,
        hooks: Option<Hooks>,
    ) -> Result<Self> {
        r.verify_files(action, &inputs.paths)?;
        let original = r.source_hash.as_ref().ok_or(Error::Invalid)?;
        if action == Action::Public {
            return Ok(Self {
                paths: inputs.paths.clone(),
                hash: original.clone(),
                scratch: None,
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
        let journal = inputs.paths[0].with_file_name(JOURNAL);
        let staged = dir.join(JOURNAL);
        if journal.try_exists()? {
            copy(&journal, &staged)?
        }
        r.verify_staged_journal(dir)?;
        let library = dir.join("library.db");
        let paths = [dir.join("core.db"), raw[1].clone()];
        transform(&raw[0], &library, hooks.library)?;
        fs::remove_file(&raw[0])?;
        let journal = staged.try_exists()?.then_some(staged.as_path());
        transform(&library, &paths[0], |source, dst| {
            (hooks.memory)(source, dst, &inputs.secrets, journal)
        })?;
        fs::remove_file(&library)?;
        let (hash, prepared) = contract::source_digest(&paths)?;
        if prepared[1] != files[1] {
            return Err(Error::Integrity);
        }
        r.verify_staged_journal(dir)?;
        Ok(Self {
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
        if let Some(scratch) = &self.scratch {
            r.verify_staged_journal(&scratch.dir)?;
            if contract::source_digest(&self.paths)?.0 != self.hash {
                return Err(Error::Integrity);
            }
        }
        Ok(())
    }
}
