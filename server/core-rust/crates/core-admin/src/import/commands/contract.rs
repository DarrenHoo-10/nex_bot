//! Private files are pinned by the supervisor. Never print paths or JSON.
use super::*;
use serde::de::DeserializeOwned;
use std::io::Read;
use std::path::{Component, PathBuf};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Preflight,
    Public,
    Primary,
}

impl Action {
    pub(super) fn parse(args: &[OsString]) -> Result<Self> {
        match args {
            [arg] if arg == "preflight" => Ok(Self::Preflight),
            [arg] if arg == "public" => Ok(Self::Public),
            [arg] if arg == "primary" => Ok(Self::Primary),
            _ => Err(Error::Invalid),
        }
    }
    fn step(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::Public => "import_public",
            Self::Primary => "import_primary",
        }
    }
    pub(super) fn scope(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Primary => "primary",
            Self::Preflight => "restored",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    version: u8,
    root: PathBuf,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub wid: Uuid,
    pub edge: Uuid,
    pub release: String,
    pub batch_root: PathBuf,
    rollback_id: Option<Uuid>,
    epoch: i64,
    step: String,
    pub pg_system_id: i64,
    primary_started: bool,
    pub snapshot: Option<String>,
    pub source_hash: Option<String>,
    backup_hash: Option<String>,
    #[serde(deserialize_with = "frozen_accounts")]
    accounts: BTreeMap<Uuid, String>,
    inputs: Option<[PathBuf; 2]>,
}

// Like the offline cleaner, accept only canonical workspaces. Detect
// duplicate entries while decoding, before the map can silently merge them.
fn frozen_accounts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<BTreeMap<Uuid, String>, D::Error> {
    struct Accounts;
    impl<'de> serde::de::Visitor<'de> for Accounts {
        type Value = BTreeMap<Uuid, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("frozen workspace roster")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut input: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            let mut names = BTreeSet::new();
            while let Some((key, name)) = input.next_entry::<String, String>()? {
                let invalid = || serde::de::Error::custom("invalid frozen roster");
                let id = Uuid::parse_str(&key).map_err(|_| invalid())?;
                if key != id.to_string()
                    || id.is_nil()
                    || !valid_hash(&name)
                    || !names.insert(name.clone())
                    || entries.insert(id, name).is_some()
                {
                    return Err(invalid());
                }
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Accounts)
}

#[derive(Deserialize)]
pub(super) struct Cluster {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub role: String,
}
#[derive(Deserialize)]
struct Postgres {
    source: Cluster,
}
#[derive(Deserialize)]
struct Site {
    wid: Uuid,
    edge: Uuid,
    release: String,
    operations_sha256: String,
    postgres: Postgres,
}
#[derive(Deserialize)]
struct Operations {
    vault: PathBuf,
    edge_root: PathBuf,
    issuer: String,
    primary_account: String,
}
#[derive(Deserialize)]
struct Manifest {
    cut: Uuid,
    epoch: i64,
    release: String,
    kind: String,
    entries: BTreeMap<String, String>,
    sizes: BTreeMap<String, u64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicPin {
    cut_id: Uuid,
    cut_epoch: i64,
    edge: Uuid,
    snapshot: String,
    identity: String,
    routes: String,
}

pub(super) struct Inputs {
    pub paths: [PathBuf; 2],
    pub cluster: Cluster,
    pub secrets: Secrets,
    pub accounts: BTreeMap<Uuid, String>,
    pub issuer: String,
}

pub(super) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hash(raw: &[u8]) -> String {
    hex(ring::digest::digest(&SHA256, raw).as_ref())
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|v| v.is_ascii_digit() || (b'a'..=b'f').contains(&v))
}

pub(super) fn private(path: &Path, dir: bool) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(Error::Source);
    }
    for parent in path.ancestors() {
        if parent.symlink_metadata()?.is_symlink() {
            return Err(Error::Source);
        }
    }
    let meta = path.symlink_metadata()?;
    if if dir { !meta.is_dir() } else { !meta.is_file() } {
        return Err(Error::Source);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || (!dir && meta.nlink() != 1) {
            return Err(Error::Source);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(Error::Source);
        }
    }
    Ok(())
}

pub(super) fn decode<T: DeserializeOwned>(input: impl Read) -> Result<T> {
    let mut bytes = Vec::new();
    input.take(1_048_577).read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 {
        return Err(Error::Invalid);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)
}

pub(super) fn json_file<T: DeserializeOwned>(path: &Path, expected: Option<&str>) -> Result<T> {
    private(path, false)?;
    let mut bytes = Vec::new();
    source::regular_file(path)?
        .take(1_048_577)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1_048_576 || expected.is_some_and(|digest| hash(&bytes) != digest) {
        return Err(Error::Integrity);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Invalid)
}

fn read_key(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    private(path, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if path.symlink_metadata()?.mode() & 0o7777 != 0o600 {
            return Err(Error::Key);
        }
    }
    let mut key = Zeroizing::new([0; 32]);
    let mut input = source::regular_file(path)?;
    if input.metadata()?.len() != 32 {
        return Err(Error::Key);
    }
    input.read_exact(&mut *key)?;
    Ok(key)
}

pub(super) fn source_digest(paths: &[PathBuf; 2]) -> Result<(String, [String; 2])> {
    let mut ctx = Context::new(&SHA256);
    let mut hashes = [String::new(), String::new()];
    for (path, hash) in paths.iter().zip(&mut hashes) {
        let digest = source::fingerprint(path)?;
        ctx.update(&digest);
        *hash = hex(&digest);
    }
    Ok((hex(ctx.finish().as_ref()), hashes))
}

impl Request {
    pub(super) fn target(&self, action: Action) -> Uuid {
        if action == Action::Public {
            self.edge
        } else {
            self.wid
        }
    }
    pub(super) fn mapping(&self, action: Action) -> Result<String> {
        let snapshot = self.snapshot.as_deref().ok_or(Error::Invalid)?;
        let base = format!(
            "first-cut-v2:{}:{}:{snapshot}",
            action.scope(),
            self.release
        );
        if action != Action::Primary {
            return Ok(base);
        }
        // import_batch.snapshot now identifies the bytes handed to Plan.
        // Bind the raw pair separately, including on a public proof replay.
        let original = if self.step == Action::Public.step() {
            source_digest(&self.paths(Action::Primary))?.0
        } else {
            self.source_hash.clone().ok_or(Error::Invalid)?
        };
        Ok(format!("{base}:prepared-v1:{original}"))
    }

    pub(super) fn validate(&self, action: Action) -> Result<()> {
        if self.version != 2
            || self.step != action.step()
            || self.epoch != self.cut_epoch
            || self.cut_epoch <= 0
            || self.rollback_id.is_some()
            || self.primary_started
            || self.wid == self.edge
            || self.accounts.contains_key(&self.wid)
            || self.accounts.contains_key(&self.edge)
            || self.wid.is_nil()
            || self.edge.is_nil()
            || self.cut_id.is_nil()
            || !valid_hash(&self.release)
            || self.pg_system_id == 0
            || self.batch_root != self.root.join(self.cut_id.to_string())
        {
            return Err(Error::Invalid);
        }
        match action {
            Action::Preflight
                if self.snapshot.is_none()
                    && self.backup_hash.as_deref().is_none_or(valid_hash)
                    && self.inputs.is_none()
                    && self.source_hash.is_none() =>
            {
                Ok(())
            }
            Action::Public | Action::Primary
                if self.snapshot.as_deref().is_some_and(valid_hash)
                    && self.source_hash.as_deref().is_some_and(valid_hash)
                    && self.inputs.as_ref() == Some(&self.paths(action)) =>
            {
                Ok(())
            }
            _ => Err(Error::Invalid),
        }
    }
    pub(super) fn paths(&self, action: Action) -> [PathBuf; 2] {
        let names = if action == Action::Public {
            ["edge-primary.sqlite", "edge-routes.sqlite"]
        } else {
            ["core.db", "runtime.db"]
        };
        names.map(|name| self.batch_root.join(action.scope()).join(name))
    }

    pub(super) fn verify_files(&self, action: Action, paths: &[PathBuf; 2]) -> Result<()> {
        let preflight = action == Action::Preflight;
        let kind = if preflight { "backup" } else { "primary" };
        let base = self.batch_root.join(kind);
        private(&base, true)?;
        private(&self.batch_root.join(action.scope()), true)?;
        let pin = if preflight {
            self.backup_hash.as_deref()
        } else {
            self.snapshot.as_deref()
        };
        let manifest: Manifest = json_file(&base.join("manifest.json"), pin)?;
        if manifest.cut != self.cut_id
            || manifest.epoch != self.cut_epoch
            || manifest.release != self.release
            || manifest.kind != kind
        {
            return Err(Error::Integrity);
        }
        for path in paths {
            private(path, false)?;
        }
        let (combined, hashes) = source_digest(paths)?;
        if !preflight && self.source_hash.as_ref() != Some(&combined) {
            return Err(Error::Integrity);
        }
        if action == Action::Public {
            let pin: PublicPin = json_file(&self.batch_root.join("public/inputs.json"), None)?;
            if pin.cut_id != self.cut_id
                || pin.cut_epoch != self.cut_epoch
                || pin.edge != self.edge
                || Some(&pin.snapshot) != self.snapshot.as_ref()
                || [pin.identity, pin.routes] != hashes
            {
                return Err(Error::Integrity);
            }
        } else {
            for ((name, path), digest) in
                ["core.db", "runtime.db"].into_iter().zip(paths).zip(hashes)
            {
                if manifest.entries.get(name) != Some(&digest)
                    || manifest.sizes.get(name) != Some(&path.metadata()?.len())
                {
                    return Err(Error::Integrity);
                }
            }
            Self::check_journal(&manifest, &self.batch_root.join(action.scope()))?;
        }
        Ok(())
    }

    pub(super) fn verify_staged_journal(&self, dir: &Path) -> Result<()> {
        let manifest: Manifest = json_file(
            &self.batch_root.join("primary/manifest.json"),
            Some(self.snapshot.as_deref().ok_or(Error::Invalid)?),
        )?;
        Self::check_journal(&manifest, dir)
    }
    fn check_journal(manifest: &Manifest, dir: &Path) -> Result<()> {
        let journal = "forget-journal.json";
        let path = dir.join(journal);
        match (manifest.entries.get(journal), path.symlink_metadata()) {
            (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            (Some(digest), Ok(_)) => {
                private(&path, false)?;
                if &hex(&source::fingerprint(&path)?) != digest {
                    return Err(Error::Integrity);
                }
                Ok(())
            }
            _ => Err(Error::Integrity),
        }
    }

    pub(super) fn load(&self, action: Action) -> Result<Inputs> {
        self.validate(action)?;
        private(&self.root, true)?;
        #[cfg(all(unix, not(test)))]
        {
            use std::os::unix::fs::MetadataExt;
            if self.root.symlink_metadata()?.uid() != 0
                || self.root.join("site.json").symlink_metadata()?.uid() != 0
            {
                return Err(Error::Source);
            }
        }
        private(&self.batch_root, true)?;
        let site: Site = json_file(&self.root.join("site.json"), None)?;
        if (site.wid, site.edge) != (self.wid, self.edge)
            || site.release != self.release
            || !valid_hash(&site.operations_sha256)
        {
            return Err(Error::Invalid);
        }
        let ops: Operations = json_file(
            &self.root.join("operations.json"),
            Some(&site.operations_sha256),
        )?;
        let mut accounts = self.accounts.clone();
        if ops.issuer.is_empty()
            || accounts.insert(self.wid, ops.primary_account).is_some()
            || accounts.values().any(|h| !valid_hash(h))
            || accounts.values().collect::<BTreeSet<_>>().len() != accounts.len()
        {
            return Err(Error::Invalid);
        }
        let root = read_key(&ops.vault)?;
        if *root != *read_key(&ops.edge_root)? {
            return Err(Error::Key);
        }
        let paths = self.paths(action);
        self.verify_files(action, &paths)?;
        Ok(Inputs {
            paths,
            cluster: site.postgres.source,
            secrets: Secrets::from_root(&*root, None)?,
            accounts,
            issuer: ops.issuer,
        })
    }
}
