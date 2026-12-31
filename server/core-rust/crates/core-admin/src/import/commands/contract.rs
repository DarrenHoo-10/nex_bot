//! Private files are pinned by the supervisor. Never print paths or JSON.
use super::*;
use ring::hmac;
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
    pub database_oid: i64,
    #[serde(default, deserialize_with = "frozen_accounts")]
    quarantined_accounts: BTreeMap<Uuid, String>,
    primary_started: bool,
    pub snapshot: Option<String>,
    pub source_hash: Option<String>,
    backup_hash: Option<String>,
    #[serde(deserialize_with = "frozen_accounts")]
    pub(super) accounts: BTreeMap<Uuid, String>,
    inputs: Option<[PathBuf; 2]>,
    // The caller cannot select an app on stdin. Bind the selection from
    // the verified operations file once across all checks of this request.
    #[serde(skip)]
    shared_app: std::sync::OnceLock<Option<String>>,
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
    // Omission is only safe for a snapshot without Feishu applications.
    #[serde(default, deserialize_with = "shared_selection")]
    shared_feishu_app_id: Option<Option<String>>,
}

fn shared_selection<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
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

/// One immutable, verified journal per command invocation. Later checks
/// compare the original handle and metadata without reopening its contents.
pub(super) struct Journal {
    pin: source::Pinned,
    content: Zeroizing<String>,
    digest: String,
}

impl Journal {
    fn load(dir: &Path) -> Result<Option<std::sync::Arc<Self>>> {
        let path = dir.join("forget-journal.json");
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Source),
            Ok(_) => private(&path, false)?,
        }
        let pin = source::Pinned::open(&path)?;
        let mut content = Zeroizing::new(String::new());
        pin.file().read_to_string(&mut content)?;
        pin.check(&path)?;
        let digest = hash(content.as_bytes());
        Ok(Some(std::sync::Arc::new(Self {
            pin,
            content,
            digest,
        })))
    }
    pub(super) fn content(&self) -> &str {
        &self.content
    }
}

pub(super) struct Inputs {
    feishu_configured: bool,
    pub journal: Option<std::sync::Arc<Journal>>,
    pub paths: [PathBuf; 2],
    pub cluster: Cluster,
    pub secrets: Secrets,
    pub receipt_auth: Option<(Action, hmac::Key)>,
    pub edge: Uuid,
    pub accounts: BTreeMap<Uuid, String>,
    pub issuer: String,
}

impl Inputs {
    /// Require an explicit choice before any Feishu app row can be projected.
    /// Reuse the authenticated read transaction instead of reopening core.db.
    pub(super) fn check_feishu(&self, db: &rusqlite::Connection) -> Result<()> {
        if !self.feishu_configured
            && db.prepare("SELECT 1 FROM pragma_table_list WHERE schema='main' AND name='personal_feishu_apps'")?.exists([])?
            && db.prepare("SELECT 1 FROM main.personal_feishu_apps LIMIT 1")?.exists([])?
        {
            eprintln!("missing shared_feishu_app_id for D18/D19");
            return Err(Error::Unmapped);
        }
        Ok(())
    }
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

fn receipt_key(root: &[u8; 32], purpose: &[u8]) -> hmac::Key {
    let master = hmac::Key::new(hmac::HMAC_SHA256, root);
    let derived = hmac::sign(&master, purpose);
    hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref())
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
    pub(super) fn configure_feishu(&self, action: Action) -> Result<()> {
        let selected = self.shared_app.get().ok_or(Error::Invalid)?;
        crate::mapping::shared_feishu::configure(selected.clone())?;
        if action != Action::Public {
            // No directory is needed for key-only stickers. A mapping with
            // a local_path cannot succeed without an authenticated image.
            let root = self.batch_root.join(action.scope()).join("feishu-stickers");
            if root.try_exists()? {
                crate::mapping::feishu::configure_images(&root)?;
            }
        }
        Ok(())
    }

    pub(super) fn mapping(&self, action: Action) -> Result<String> {
        let snapshot = self.snapshot.as_deref().ok_or(Error::Invalid)?;
        // A different Feishu split must invalidate both batches.
        let revision = match self.shared_app.get() {
            Some(Some(id)) => core_domain::domains::identity::hash(&format!(
                "{}\0shared-feishu-v1\0{id}",
                self.release
            )),
            _ => self.release.clone(),
        };
        // Both projections must come from a release that checked the
        // stopped channel backlog and the 0685 receipt defaults.
        let base = format!(
            "first-cut-v2:{}:{revision}:{snapshot}:channel-input-v2:stock-origin-v1:{}",
            action.scope(),
            stock::version()
        );
        if action == Action::Public {
            // Bind retries to the exact roster the controller provisioned.
            // Both fields have fixed canonical alphabets.
            let pairs = self
                .accounts
                .iter()
                .map(|(wid, key)| format!("{wid}:{key}"))
                .collect::<Vec<_>>()
                .join(",");
            let roster = core_domain::domains::identity::hash(&pairs);
            // Require the two-way frozen directory check even for sealed replay.
            return Ok(format!(
                "{base}:roster-v1:{roster}:frozen-device-v1:legacy-origin-v2"
            ));
        }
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
        Ok(format!(
            "{base}:{}:prepared-v2:{}:{original}",
            approvals::VERSION,
            preparation::version()
        ))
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
            || !(1..=i64::from(u32::MAX)).contains(&self.database_oid)
            || !self.quarantined_accounts.is_empty()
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

    // The public action may inspect only the primary core projection. Do
    // not open the private journal or runtime.db to compare Stock origins.
    pub(super) fn stock_anchor(&self) -> Result<String> {
        let paths = self.paths(Action::Public);
        let raw = self.paths(Action::Primary);
        for path in [&paths[0], &paths[1], &raw[0]] {
            private(path, false)?;
        }
        let base = self.batch_root.join("primary");
        private(&base, true)?;
        private(&self.batch_root.join("public"), true)?;
        let m: Manifest = json_file(&base.join("manifest.json"), self.snapshot.as_deref())?;
        let p: PublicPin = json_file(&self.batch_root.join("public/inputs.json"), None)?;
        let (gateway, [identity, routes]) = source_digest(&paths)?;
        if m.cut != self.cut_id
            || m.epoch != self.cut_epoch
            || m.kind != "primary"
            || m.release != self.release
            || p.cut_id != self.cut_id
            || p.cut_epoch != self.cut_epoch
            || p.edge != self.edge
            || Some(&p.snapshot) != self.snapshot.as_ref()
            || p.identity != identity
            || p.routes != routes
            || m.entries.get("core.db") != Some(&hex(&source::fingerprint(&raw[0])?))
            || m.sizes.get("core.db") != Some(&raw[0].metadata()?.len())
        {
            return Err(Error::Integrity);
        }
        Ok(gateway)
    }

    pub(super) fn verify_files(
        &self,
        action: Action,
        paths: &[PathBuf; 2],
        journal: Option<&Journal>,
    ) -> Result<()> {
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
        }
        let path = self
            .batch_root
            .join(action.scope())
            .join("forget-journal.json");
        let digest = if action == Action::Public {
            None
        } else {
            manifest.entries.get("forget-journal.json")
        };
        match (digest, journal, path.symlink_metadata()) {
            (None, None, Err(e))
                if e.kind() == std::io::ErrorKind::NotFound
                    && (action == Action::Public
                        || !manifest.sizes.contains_key("forget-journal.json")) =>
            {
                Ok(())
            }
            (Some(expected), Some(j), Ok(_))
                if *expected == j.digest
                    && manifest.sizes.get("forget-journal.json").copied()
                        == Some(j.content.len() as u64) =>
            {
                private(&path, false)?;
                j.pin.check(&path)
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
        let edge_root = read_key(&ops.edge_root)?;
        if *root != *edge_root {
            return Err(Error::Key);
        }
        let paths = self.paths(action);
        let journal = if action == Action::Public {
            None
        } else {
            let dir = self.batch_root.join(action.scope());
            private(&dir, true)?;
            Journal::load(&dir)?
        };
        self.verify_files(action, &paths, journal.as_deref())?;
        let feishu_configured = ops.shared_feishu_app_id.is_some();
        let app = ops.shared_feishu_app_id.flatten();
        if app
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.trim() != id || id.contains(char::is_control))
        {
            return Err(Error::Invalid);
        }
        if self.shared_app.get_or_init(|| app.clone()) != &app {
            return Err(Error::BatchConflict);
        }
        Ok(Inputs {
            edge: self.edge,
            feishu_configured,
            journal,
            paths,
            cluster: site.postgres.source,
            secrets: Secrets::from_root(&*root, None)?,
            // Keep receipt signing separate for each authority, even when
            // both roots are identical. Only a tag goes to the local file.
            receipt_auth: match action {
                Action::Preflight => None,
                Action::Public => Some((
                    action,
                    receipt_key(&edge_root, b"nex/first-cut/public-verification/v1"),
                )),
                Action::Primary => Some((
                    action,
                    receipt_key(&root, b"nex/first-cut/primary-verification/v1"),
                )),
            },
            accounts,
            issuer: ops.issuer,
        })
    }

    /// Constructs a strictly single-account (`accounts = {}`, `shared_app = None`)
    /// `Request` + `Inputs` pair for forward finalization without touching or
    /// relaxing the first-cut `Request::load` path.
    pub(super) fn for_forward_finalize(
        action: Action,
        spec: &super::forward::BridgeCut,
    ) -> Result<(Self, Inputs)> {
        if !matches!(action, Action::Public | Action::Primary)
            || !valid_hash(&spec.workspace_key)
            || !valid_hash(&spec.release)
            || !valid_hash(&spec.snapshot)
            || !valid_hash(&spec.public_source_hash)
            || !valid_hash(&spec.primary_source_hash)
            || spec.issuer.is_empty()
        {
            return Err(Error::Invalid);
        }
        let source_hash = if action == Action::Public {
            spec.public_source_hash.clone()
        } else {
            spec.primary_source_hash.clone()
        };
        let shared_app = std::sync::OnceLock::new();
        let _ = shared_app.set(None);
        let mut req = Self {
            version: 2,
            root: spec.root.clone(),
            cut_id: spec.cut_id,
            cut_epoch: spec.cut_epoch,
            wid: spec.app_wid,
            edge: spec.edge_wid,
            release: spec.release.clone(),
            batch_root: spec.batch_root.clone(),
            rollback_id: None,
            epoch: spec.cut_epoch,
            step: action.step().to_owned(),
            pg_system_id: spec.pg_system_id,
            database_oid: spec.database_oid,
            quarantined_accounts: BTreeMap::new(),
            primary_started: false,
            snapshot: Some(spec.snapshot.clone()),
            source_hash: Some(source_hash),
            backup_hash: None,
            accounts: BTreeMap::new(),
            inputs: None,
            shared_app,
        };
        let paths = req.paths(action);
        req.inputs = Some(paths.clone());
        req.validate(action)?;
        private(&req.root, true)?;
        private(&req.batch_root, true)?;

        let vault_root = read_key(&spec.vault_root_key_path)?;
        let edge_root = read_key(&spec.edge_root_key_path)?;
        if *vault_root != *edge_root {
            return Err(Error::Key);
        }
        let derived_scope = spec.derived_key.then_some(spec.workspace_key.as_str());
        let secrets = Secrets::from_root(&*vault_root, derived_scope)?;

        let journal = if action == Action::Public {
            None
        } else {
            let dir = req.batch_root.join(action.scope());
            private(&dir, true)?;
            Journal::load(&dir)?
        };
        req.verify_files(action, &paths, journal.as_deref())?;

        let mut accounts = BTreeMap::new();
        accounts.insert(spec.app_wid, spec.workspace_key.clone());

        let inputs = Inputs {
            edge: spec.edge_wid,
            feishu_configured: true,
            journal,
            paths,
            cluster: Cluster {
                socket: spec.cluster.socket.clone(),
                port: spec.cluster.port,
                database: spec.cluster.database.clone(),
                role: spec.cluster.role.clone(),
            },
            secrets,
            receipt_auth: Some(match action {
                Action::Public => (
                    Action::Public,
                    receipt_key(&edge_root, b"nex/first-cut/public-verification/v1"),
                ),
                Action::Primary => (
                    Action::Primary,
                    receipt_key(&vault_root, b"nex/first-cut/primary-verification/v1"),
                ),
                Action::Preflight => return Err(Error::Invalid),
            }),
            accounts,
            issuer: spec.issuer.clone(),
        };
        Ok((req, inputs))
    }

    /// Constructs a primary-only `Request` + `Inputs` pair for importing a
    /// single workspace into a shared multi-workspace PostgreSQL database
    /// without touching `Request::load` or `Request::for_forward_finalize`.
    pub(super) fn for_shared_primary(spec: &super::shared::SharedCut) -> Result<(Self, Inputs)> {
        if spec.app_wid.is_nil()
            || spec.cut_id.is_nil()
            || spec.cut_epoch <= 0
            || !valid_hash(&spec.workspace_key)
            || spec.workspace_key == "edge"
            || !valid_hash(&spec.release)
            || !valid_hash(&spec.snapshot)
            || !valid_hash(&spec.primary_source_hash)
            || spec.issuer.is_empty()
        {
            return Err(Error::Invalid);
        }
        if spec
            .shared_feishu_app_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.trim() != id || id.contains(char::is_control))
        {
            return Err(Error::Invalid);
        }
        let sentinel_edge = {
            let candidate = Uuid::from_u128(1);
            if candidate == spec.app_wid {
                Uuid::from_u128(2)
            } else {
                candidate
            }
        };
        let shared_app = std::sync::OnceLock::new();
        let _ = shared_app.set(spec.shared_feishu_app_id.clone());
        let mut req = Self {
            version: 2,
            root: spec.root.clone(),
            cut_id: spec.cut_id,
            cut_epoch: spec.cut_epoch,
            wid: spec.app_wid,
            edge: sentinel_edge,
            release: spec.release.clone(),
            batch_root: spec.batch_root.clone(),
            rollback_id: None,
            epoch: spec.cut_epoch,
            step: Action::Primary.step().to_owned(),
            pg_system_id: spec.pg_system_id,
            database_oid: spec.database_oid,
            quarantined_accounts: BTreeMap::new(),
            primary_started: false,
            snapshot: Some(spec.snapshot.clone()),
            source_hash: Some(spec.primary_source_hash.clone()),
            backup_hash: None,
            accounts: BTreeMap::new(),
            inputs: None,
            shared_app,
        };
        let paths = req.paths(Action::Primary);
        req.inputs = Some(paths.clone());
        req.validate(Action::Primary)?;
        private(&req.root, true)?;
        private(&req.batch_root, true)?;

        let vault_root = read_key(&spec.vault_root_key_path)?;
        let derived_scope = spec.derived_key.then_some(spec.workspace_key.as_str());
        let secrets = Secrets::from_root(&*vault_root, derived_scope)?;

        let dir = req.batch_root.join(Action::Primary.scope());
        private(&dir, true)?;
        let journal = Journal::load(&dir)?;
        req.verify_files(Action::Primary, &paths, journal.as_deref())?;

        let mut accounts = BTreeMap::new();
        accounts.insert(spec.app_wid, spec.workspace_key.clone());

        let inputs = Inputs {
            edge: sentinel_edge,
            feishu_configured: true,
            journal,
            paths,
            cluster: Cluster {
                socket: spec.cluster.socket.clone(),
                port: spec.cluster.port,
                database: spec.cluster.database.clone(),
                role: spec.cluster.role.clone(),
            },
            secrets,
            receipt_auth: Some((
                Action::Primary,
                receipt_key(&vault_root, b"nex/first-cut/primary-verification/v1"),
            )),
            accounts,
            issuer: spec.issuer.clone(),
        };
        Ok((req, inputs))
    }
}

/// Use the immutable, pinned extraction. Do not open live legacy databases
/// or infer the frozen inventory by enumerating workspace directories.
pub(crate) fn frozen_session_counts(
    batch: &Path,
    cut: Uuid,
    epoch: u64,
    edge: Uuid,
    snapshot: &str,
    accounts: &BTreeMap<Uuid, String>,
) -> Result<BTreeMap<Uuid, u64>> {
    let dir = batch.join("public");
    private(&dir, true)?;
    let pin: PublicPin = json_file(&dir.join("inputs.json"), None)?;
    let path = dir.join("edge-routes.sqlite");
    private(&path, false)?;
    if pin.cut_id != cut
        || u64::try_from(pin.cut_epoch).ok() != Some(epoch)
        || pin.edge != edge
        || pin.snapshot != snapshot
        || pin.routes != hex(&source::fingerprint(&path)?)
    {
        return Err(Error::Integrity);
    }
    let source = source::Source::reader(&path)?;
    let mut stmt=source.0.prepare("SELECT a.target_wid,a.issuer,a.subject,count(l.digest)
        FROM accounts a LEFT JOIN routes r ON r.target_wid=a.target_wid AND r.kind='session' AND r.target='N'
        LEFT JOIN legacy l ON l.kind=r.kind AND l.digest=r.digest AND l.issuer=a.issuer AND l.subject=a.subject
        GROUP BY a.target_wid,a.issuer,a.subject")?;
    let mut rows = stmt.query([])?;
    let mut counts = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id = Uuid::parse_str(&row.get::<_, String>(0)?).map_err(|_| Error::Integrity)?;
        if let Some(name) = accounts.get(&id) {
            let identity = (row.get::<_, String>(1)?, row.get::<_, String>(2)?);
            let key = core_domain::domains::identity::hash(
                &serde_json::to_string(&identity).map_err(|_| Error::Integrity)?,
            );
            if *name != key || counts.insert(id, row.get(3)?).is_some() {
                return Err(Error::Integrity);
            }
        }
    }
    if counts.len() != accounts.len() {
        return Err(Error::Integrity);
    }
    Ok(counts)
}

/// Exercise both halves of the real handoff from the Windows installer fixture.
#[cfg(all(test, windows))]
pub(crate) fn load_installed_feishu(request: &[u8]) -> Result<Option<String>> {
    let req: Request = decode(request)?;
    let inputs = req.load(Action::Preflight)?;
    let db = source::Source::reader(&inputs.paths[0])?;
    inputs.check_feishu(&db.0)?;
    req.shared_app.into_inner().ok_or(Error::Invalid)
}
