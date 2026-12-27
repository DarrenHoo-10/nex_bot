//! Inputs are closed, allowlisted backups. Never attach another account's DB
//! to a writable connection or take its secrets into G's import plan.
use crate::import::{Column, Error, Kind, Mapping, Result, Snapshot};
use core_domain::domains::identity::{Key, hash};
use rusqlite::{Connection, OpenFlags, params};
use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub struct Frozen<'a> {
    pub path: &'a Path,
    pub target: Uuid,
    /// Approved SHA-256 of JSON [issuer,subject] from the cutover inventory.
    pub account: &'a str,
}

#[derive(Default, Debug)]
pub struct Counts {
    pub expired: usize,
    pub missing: usize,
    pub sessions: usize,
    pub resources: usize,
}

pub struct Prepared {
    pub primary: PathBuf,
    pub directory: PathBuf,
    pub counts: Counts,
}
impl Prepared {
    /// Keep these exact files until the import generation is sealed, including
    /// across a resume. Supply all G mappings for the primary copy.
    pub fn snapshots<'a>(&'a self, tables: &'a [Mapping]) -> [Snapshot<'a>; 2] {
        [
            Snapshot {
                path: &self.primary,
                tables,
            },
            Snapshot {
                path: &self.directory,
                tables: DIRECTORY,
            },
        ]
    }
}

pub const DIRECTORY: &[Mapping] = &[
    Mapping::copy(
        "accounts",
        "control.identity",
        &["issuer", "subject"],
        &[
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
            Column::new("target_wid", Kind::Uuid),
            Column::new("verified_at", Kind::Timestamptz),
            Column::new("version", Kind::Integer),
        ],
    ),
    Mapping::copy(
        "routes",
        "control.route",
        &["kind", "digest"],
        &[
            Column::new("kind", Kind::Text),
            Column::new("digest", Kind::Bytes),
            Column::new("target_wid", Kind::Uuid),
            Column::new("target", Kind::Text),
            Column::new("route_version", Kind::Integer),
            Column::new("session_version", Kind::Integer),
            Column::new("expires_at", Kind::Timestamptz),
        ],
    ),
    Mapping::copy(
        "legacy",
        "control.legacy_session",
        &["digest"],
        &[
            Column::new("digest", Kind::Bytes),
            Column::new("kind", Kind::Text),
            Column::new("session_id", Kind::Text),
            Column::new("issuer", Kind::Text),
            Column::new("subject", Kind::Text),
        ],
    ),
    Mapping::copy(
        "resources",
        "control.resource_route",
        &["kind", "digest"],
        &[
            Column::new("kind", Kind::Text),
            Column::new("digest", Kind::Bytes),
            Column::new("principal", Kind::Text),
        ],
    ),
];
const SCHEMA:&str="
CREATE TABLE accounts(issuer TEXT,subject TEXT,target_wid TEXT UNIQUE,verified_at INTEGER,version INTEGER,PRIMARY KEY(issuer,subject));
CREATE TABLE routes(kind TEXT,digest BLOB,target_wid TEXT,target TEXT,route_version INTEGER,session_version INTEGER,expires_at INTEGER,PRIMARY KEY(kind,digest));
CREATE TABLE legacy(digest BLOB PRIMARY KEY,kind TEXT,session_id TEXT,issuer TEXT,subject TEXT);
CREATE TABLE resources(kind TEXT,digest BLOB,principal TEXT,PRIMARY KEY(kind,digest));";

fn source(path: &Path, full_check: bool) -> Result<Connection> {
    if !path.symlink_metadata()?.is_file() {
        return Err(Error::Source);
    }
    for ext in ["-wal", "-journal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        if Path::new(&name).try_exists()? {
            return Err(Error::Source);
        }
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF; BEGIN")?;
    if full_check && db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? != "ok"
    {
        return Err(Error::Integrity);
    }
    Ok(db)
}
fn new_file(path: &Path) -> Result<Connection> {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.create_new(true).write(true).open(path)?;
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}

pub fn prepare_directory(
    out: &Path,
    primary: &Frozen<'_>,
    legacy: &[Frozen<'_>],
    approved: &[(Uuid, &str)],
    issuer: &str,
    at: i64,
    key: &Key,
) -> Result<Prepared> {
    // Standalone callers have no proof that an empty inventory reflects a
    // stopped service. Keep requiring an explicit list on this entry point.
    if approved.is_empty() {
        return Err(Error::Invalid);
    }
    build_directory(out, primary, (legacy, approved), issuer, at, key, true)
}

/// The controller has verified the full backups before the outage and has
/// independently observed all Node processes and database handles closed.
/// Read only the directory projection from each live legacy database here.
pub(crate) fn prepare_stopped_directory(
    out: &Path,
    primary: &Frozen<'_>,
    legacy: &[Frozen<'_>],
    approved: &[(Uuid, &str)],
    issuer: &str,
    at: i64,
    key: &Key,
) -> Result<Prepared> {
    build_directory(out, primary, (legacy, approved), issuer, at, key, false)
}

fn build_directory(
    out: &Path,
    primary: &Frozen<'_>,
    (legacy, approved): (&[Frozen<'_>], &[(Uuid, &str)]),
    issuer: &str,
    at: i64,
    key: &Key,
    full_legacy_check: bool,
) -> Result<Prepared> {
    let mut ids = BTreeSet::new();
    let inventory: BTreeSet<_> = approved.iter().copied().collect();
    let mut accounts = BTreeSet::new();
    if approved.len() != legacy.len()
        || inventory.len() != approved.len()
        || legacy
            .iter()
            .any(|a| !inventory.contains(&(a.target, a.account)))
        || issuer.is_empty()
        || at <= 0
        || std::iter::once(primary)
            .chain(legacy)
            .any(|a| a.target.is_nil() || !ids.insert(a.target) || !accounts.insert(a.account))
    {
        return Err(Error::Invalid);
    }
    let mut prepared = Prepared {
        primary: out.join("edge-primary.sqlite"),
        directory: out.join("edge-routes.sqlite"),
        counts: Counts::default(),
    };
    let db = source(primary.path, true)?;
    let mut copy = new_file(&prepared.primary)?;
    rusqlite::backup::Backup::new(&db, &mut copy)?.run_to_completion(
        256,
        std::time::Duration::from_millis(1),
        None,
    )?;
    copy.execute_batch("PRAGMA trusted_schema=OFF; BEGIN IMMEDIATE")?;
    let counts = &mut prepared.counts;
    counts.expired = copy.execute(
        "DELETE FROM login_transactions WHERE status='pending' AND expires_at<=?1",
        [at],
    )?;
    counts.missing=copy.execute("DELETE FROM login_transactions WHERE status='pending' AND NOT EXISTS
        (SELECT 1 FROM secrets WHERE id=secret_ref AND id GLOB 'identity-login:*' AND length(ciphertext)>0)",[])?;
    // Missing logins may leave empty secret placeholders. A nonempty
    // ciphertext (even an orphan) always goes through the import verifier.
    copy.execute_batch("DELETE FROM secrets WHERE id GLOB 'identity-login:*' AND (ciphertext IS NULL OR ciphertext=''); COMMIT")?;
    let stage = new_file(&prepared.directory)?;
    stage.execute_batch(SCHEMA)?;
    stage.execute_batch("BEGIN IMMEDIATE")?;
    let mut index = Index {
        stage: &stage,
        issuer,
        at,
        key,
        counts,
    };
    index.collect(&db, primary, "W")?;
    for account in legacy {
        index.collect(&source(account.path, full_legacy_check)?, account, "N")?;
    }
    let mut sessions = stage.prepare("SELECT 1 FROM legacy WHERE digest=?")?;
    for digest in db
        .prepare("SELECT token_hash FROM user_sessions WHERE protocol='native-v1'")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        if sessions.exists([decode(&digest?)?])? {
            return Err(Error::Integrity);
        }
    }
    stage.execute_batch("COMMIT")?;
    Ok(prepared)
}
struct Index<'a> {
    stage: &'a Connection,
    issuer: &'a str,
    at: i64,
    key: &'a Key,
    counts: &'a mut Counts,
}
fn decode(s: &str) -> Result<Vec<u8>> {
    if s.len() != 64 || !s.is_ascii() {
        return Err(Error::Invalid);
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| Error::Invalid))
        .collect()
}

impl Index<'_> {
    fn collect(&mut self, db: &Connection, account: &Frozen<'_>, target: &str) -> Result<()> {
        let (subject, ext):(String,String)=db.query_row("SELECT e.subject,e.id FROM identity_provider p
            JOIN external_identities e ON e.id=p.external_identity_id JOIN workspaces w ON w.owner_user_id=e.user_id
            JOIN memberships m ON m.workspace_id=w.id AND m.user_id=e.user_id JOIN users u ON u.id=e.user_id
            WHERE p.connected=1 AND p.base_url=e.issuer AND e.issuer=? AND e.status='active' AND e.revoked_at IS NULL
            AND u.status='active' AND m.status='active' AND w.status='active' AND u.id='local-owner' AND w.id='personal'
            AND NOT EXISTS(SELECT 1 FROM deleted_subjects WHERE issuer=e.issuer AND subject=e.subject)",[self.issuer],
            |r|Ok((r.get(0)?,r.get(1)?)))?;
        let approved =
            serde_json::to_string(&(self.issuer, &subject)).map_err(|_| Error::Invalid)?;
        if subject.is_empty() || hash(&approved) != account.account {
            return Err(Error::Integrity);
        }
        let wid = account.target.to_string();
        self.stage.execute(
            "INSERT INTO accounts VALUES(?,?,?,?,1)",
            params![self.issuer, subject, wid, self.at],
        )?;
        if target == "N" {
            let mut stmt=db.prepare("SELECT s.id,s.token_hash,s.version,s.expires_at, EXISTS(
             SELECT 1 FROM secrets WHERE id=s.upstream_session_ref AND length(ciphertext)>0)
             FROM user_sessions s WHERE s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>?
             AND s.external_identity_id=? AND s.workspace_id='personal' AND s.user_id='local-owner' ORDER BY s.id")?;
            let mut rows = stmt.query(params![self.at, ext])?;
            while let Some(row) = rows.next()? {
                let digest = decode(&row.get::<_, String>(1)?)?;
                let version = row.get::<_, i64>(2)?;
                if version < 1 || !row.get::<_, bool>(4)? {
                    return Err(Error::Integrity);
                }
                self.stage.execute(
                    "INSERT INTO routes VALUES('session',?,?,'N',1,?,?)",
                    params![digest, wid, version, row.get::<_, i64>(3)?],
                )?;
                self.stage.execute(
                    "INSERT INTO legacy VALUES(?,'session',?,?,?)",
                    params![digest, row.get::<_, String>(0)?, self.issuer, subject],
                )?;
                self.counts.sessions += 1;
            }
        }
        // The old Linux pairing codes and connector OAuth attempts are held
        // in process memory. Only external bot codes persist in SQLite.
        let mut resources=db.prepare("SELECT 'device',c.access_hash,d.id,d.version,c.access_expires_at
            FROM device_credentials c JOIN devices d ON d.id=c.device_id WHERE d.status='bound' AND c.status='active' AND c.access_expires_at>?1
            UNION ALL SELECT 'ext',e.token_hash,e.bot_id,1,253402300799000 FROM external_bots e JOIN bots b ON b.id=e.bot_id WHERE b.status='active'
            UNION ALL SELECT 'signal',e.signal_key_hash,e.bot_id,1,253402300799000 FROM external_bots e JOIN bots b ON b.id=e.bot_id WHERE b.status='active' AND e.signal_key_hash IS NOT NULL
            UNION ALL SELECT 'github',id,'github.hook:'||id,1,253402300799000 FROM personal_connector_monitors WHERE enabled=1
            UNION ALL SELECT 'ext_pair',code_hash,'ext_pair',1,expires_at FROM external_bot_pairing_codes WHERE status='pending' AND expires_at>?1
            ORDER BY 1,2")?;
        let mut rows = resources.query([self.at])?;
        while let Some(row) = rows.next()? {
            let kind = row.get::<_, String>(0)?;
            let raw = row.get::<_, String>(1)?;
            let digest = match kind.as_str() {
                "github" => decode(&hash(&raw))?,
                "ext_pair" => {
                    decode(&raw)?;
                    decode(&self.key.routing_digest(&kind, &raw))?
                }
                _ => decode(&raw)?,
            };
            self.stage.execute(
                "INSERT INTO routes VALUES(?,?,?,?,?,0,?)",
                params![
                    kind,
                    digest,
                    wid,
                    target,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?
                ],
            )?;
            self.stage.execute(
                "INSERT INTO resources VALUES(?,?,?)",
                params![kind, digest, row.get::<_, String>(2)?],
            )?;
            self.counts.resources += 1;
        }
        Ok(())
    }
}
