//! Immutable ciphertext followed by atomic replacement of latest.json.
//! A dead exporter releases the OS lock. A partially written file can never
//! become the latest generation. No plaintext sidecars, even temporarily.
use super::{Error, Result, Scope, Snapshot, files};
use core_domain::legacy_crypto::WorkspaceCipher;
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Supplement {
    pub cut_id: Uuid,
    pub cut_epoch: u64,
    pub captured_ms: i64,
    #[serde(default)]
    pub frozen: bool,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct TableCheck {
    count: usize,
    sha256: String,
}

struct HashWriter(Context);
impl Write for HashWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn checks(snapshot: &Snapshot) -> Result<BTreeMap<String, TableCheck>> {
    let mut out = BTreeMap::new();
    for (kind, tables) in [
        ("state", &snapshot.state),
        ("inventory", &snapshot.inventory),
        ("evidence", &snapshot.evidence),
    ] {
        for (name, rows) in tables {
            let mut h = HashWriter(Context::new(&SHA256));
            serde_json::to_writer(&mut h, rows).map_err(|_| Error::Invalid)?;
            let sha256 =
                h.0.finish()
                    .as_ref()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
            out.insert(
                format!("{kind}.{name}"),
                TableCheck {
                    count: rows.len(),
                    sha256,
                },
            );
        }
    }
    Ok(out)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    snapshot: T,
    tables: BTreeMap<String, TableCheck>,
}

fn key(path: &Path) -> Result<WorkspaceCipher> {
    files::private(path, false).map_err(|_| Error::Key)?;
    let mut secret = Zeroizing::new([0u8; 32]);
    let mut file = File::open(path)?;
    if file.metadata()?.len() != 32 {
        return Err(Error::Key);
    }
    file.read_exact(&mut *secret)?;
    WorkspaceCipher::from_workspace_key(&*secret).map_err(|_| Error::Key)
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Supplement {
    pub(super) fn path(&self, dir: &Path) -> Result<PathBuf> {
        if !valid_hash(&self.sha256) || self.captured_ms <= 0 {
            return Err(Error::Integrity);
        }
        Ok(dir.join(format!("{}-{}.enc", self.captured_ms, self.sha256)))
    }
    fn check(&self, scope: Scope, now: i64) -> Result<()> {
        if scope.cut_id != self.cut_id
            || scope.cut_epoch != self.cut_epoch
            || !(-5_000..=900_000).contains(&now.saturating_sub(self.captured_ms))
        {
            return Err(Error::Integrity);
        }
        Ok(())
    }
}

pub(super) fn directory(root: &Path, scope: Scope) -> PathBuf {
    root.join(format!("{}-{}", scope.cut_id, scope.cut_epoch))
}
pub(super) struct Store {
    dir: PathBuf,
    scope: Scope,
    cipher: WorkspaceCipher,
}
impl Store {
    pub(super) fn open(root: &Path, key_file: &Path, scope: Scope) -> Result<Self> {
        scope.validate()?;
        let cipher = key(key_file)?;
        files::private(root, true).map_err(|_| Error::Source)?;
        let dir = directory(root, scope);
        files::directory(&dir).map_err(|_| Error::Source)?;
        Ok(Self { dir, scope, cipher })
    }
    pub(super) fn lock(&self) -> Result<File> {
        let path = self.dir.join("export.lock");
        let file = if path.try_exists()? {
            files::private(&path, false).map_err(|_| Error::Source)?;
            File::options().read(true).write(true).open(path)?
        } else {
            files::create(&path).map_err(|_| Error::AlreadyRunning)?
        };
        file.try_lock().map_err(|_| Error::AlreadyRunning)?;
        Ok(file)
    }
    pub(super) fn publish(&self, snapshot: &Snapshot) -> Result<Supplement> {
        validate_coverage(snapshot)?;
        if snapshot.scope != self.scope || !snapshot.public_ready || snapshot.captured_ms <= 0 {
            return Err(Error::Integrity);
        }
        let latest = self.dir.join("latest.json");
        if let Ok(previous) = files::json::<Supplement>(&latest)
            && previous.captured_ms > snapshot.captured_ms
        {
            return Err(Error::Integrity);
        }
        let encoded = self
            .cipher
            .encrypt_json(&Envelope {
                snapshot,
                tables: checks(snapshot)?,
            })
            .map_err(|_| Error::Key)?;
        let temp = self.dir.join(Uuid::new_v4().to_string());
        let mut f = files::create(&temp).map_err(|_| Error::Source)?;
        let _cleanup = files::Temporary::file(temp.clone());
        f.write_all(encoded.as_bytes())?;
        files::full_sync(&f)?;
        drop(f);
        drop(encoded);
        let meta = Supplement {
            cut_id: self.scope.cut_id,
            cut_epoch: self.scope.cut_epoch,
            captured_ms: snapshot.captured_ms,
            frozen: snapshot.frozen,
            sha256: files::hash(&temp).map_err(|_| Error::Source)?,
        };
        // Verify the actual disk bytes before advancing the only pointer.
        let saved = fs::read_to_string(&temp)?;
        if !self.cipher.verify(&saved) {
            return Err(Error::Integrity);
        }
        let dest = meta.path(&self.dir)?;
        fs::rename(&temp, &dest)?;
        files::sync_dir(&self.dir).map_err(|_| Error::Source)?;
        files::save(&latest, &meta).map_err(|_| Error::Source)?;
        self.rotate(&dest, snapshot.captured_ms)?;
        Ok(meta)
    }

    fn rotate(&self, current: &Path, now: i64) -> Result<()> {
        let mut old = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((time, digest)) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".enc"))
                .and_then(|s| s.split_once('-'))
            else {
                continue;
            };
            if let Ok(ms) = time.parse::<i64>()
                && (1..=now).contains(&ms)
                && valid_hash(digest)
                && entry.path() != current
                && entry.file_type()?.is_file()
            {
                old.push((ms, entry.path()));
            }
        }
        old.sort_unstable_by(|a, b| b.cmp(a));
        for (_, path) in old.into_iter().skip(2) {
            fs::remove_file(path)?;
        }
        files::sync_dir(&self.dir).map_err(|_| Error::Source)
    }
}

/// Read a previously selected generation without creating or updating files.
/// The controller separately checks the cut start. A time comparison cannot
/// establish whether this transaction saw the freeze.
pub fn load(
    root: &Path,
    key_file: &Path,
    scope: Scope,
    meta: &Supplement,
    now_ms: i64,
) -> Result<Snapshot> {
    scope.validate()?;
    meta.check(scope, now_ms)?;
    let dir = directory(root, scope);
    files::private(root, true).map_err(|_| Error::Source)?;
    files::private(&dir, true).map_err(|_| Error::Source)?;
    let path = meta.path(&dir)?;
    if files::hash(&path).map_err(|_| Error::Source)? != meta.sha256 {
        return Err(Error::Integrity);
    }
    let encoded = fs::read_to_string(path)?;
    let Envelope { snapshot, tables }: Envelope<Snapshot> = key(key_file)?
        .decrypt_json(&encoded)
        .map_err(|_| Error::Integrity)?;
    validate_coverage(&snapshot)?;
    if snapshot.format != 1
        || snapshot.scope != scope
        || snapshot.captured_ms != meta.captured_ms
        || snapshot.frozen != meta.frozen
        || !snapshot.public_ready
        || tables != checks(&snapshot)?
    {
        return Err(Error::Integrity);
    }
    Ok(snapshot)
}

fn validate_coverage(snapshot: &Snapshot) -> Result<()> {
    if !cfg!(test) && snapshot.primary_ready && !snapshot.unavailable.is_empty() {
        return Err(Error::Unmapped);
    }
    Ok(())
}
