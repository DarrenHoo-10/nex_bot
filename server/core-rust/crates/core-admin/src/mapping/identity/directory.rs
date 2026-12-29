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

mod devices;

const CLI_TICKET_MS: i64 = 3_600_000;

fn image_deadline(at: i64) -> Result<i64> {
    at.checked_add(CLI_TICKET_MS)
        .filter(|_| at > 0)
        .ok_or(Error::Invalid)
}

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
    Mapping {
        defaults: &["imported"],
        ..Mapping::copy(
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
        )
    },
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

pub(crate) fn source(path: &Path, full_check: bool) -> Result<Connection> {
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
    let db = crate::switch::node_db::immutable(path).map_err(|_| Error::Source)?;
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
        skip_orphan_images: false,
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
/// Apply the same owner checks and W routing transformations without making a
/// second on-disk copy of the account or writing any credentials to the stage.
pub(crate) fn unified_index(
    db: &Connection,
    account: &Frozen<'_>,
    issuer: &str,
    at: i64,
    key: &Key,
) -> Result<Connection> {
    let stage = Connection::open_in_memory()?;
    stage.execute_batch(SCHEMA)?;
    Index {
        stage: &stage,
        issuer,
        at,
        key,
        counts: &mut Counts::default(),
        skip_orphan_images: true,
    }
    .collect(db, account, "W")?;
    Ok(stage)
}

struct Index<'a> {
    stage: &'a Connection,
    issuer: &'a str,
    at: i64,
    key: &'a Key,
    counts: &'a mut Counts,
    skip_orphan_images: bool,
}
pub(crate) fn decode(s: &str) -> Result<Vec<u8>> {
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
        let has_deleted_subjects = db
            .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='deleted_subjects'")?
            .exists([])?;
        let owner_sql = if has_deleted_subjects {
            "SELECT e.subject,e.id FROM identity_provider p
            JOIN external_identities e ON e.id=p.external_identity_id JOIN workspaces w ON w.owner_user_id=e.user_id
            JOIN memberships m ON m.workspace_id=w.id AND m.user_id=e.user_id JOIN users u ON u.id=e.user_id
            WHERE p.connected=1 AND p.base_url=e.issuer AND e.issuer=? AND e.status='active' AND e.revoked_at IS NULL
            AND u.status='active' AND m.status='active' AND w.status='active' AND u.id='local-owner' AND w.id='personal'
            AND NOT EXISTS(SELECT 1 FROM deleted_subjects WHERE issuer=e.issuer AND subject=e.subject)"
        } else {
            "SELECT e.subject,e.id FROM identity_provider p
            JOIN external_identities e ON e.id=p.external_identity_id JOIN workspaces w ON w.owner_user_id=e.user_id
            JOIN memberships m ON m.workspace_id=w.id AND m.user_id=e.user_id JOIN users u ON u.id=e.user_id
            WHERE p.connected=1 AND p.base_url=e.issuer AND e.issuer=? AND e.status='active' AND e.revoked_at IS NULL
            AND u.status='active' AND m.status='active' AND w.status='active' AND u.id='local-owner' AND w.id='personal'"
        };
        let mut owner = db.prepare(owner_sql)?;
        let mut owners = owner.query_map([self.issuer], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let (subject, ext) = owners.next().transpose()?.ok_or(Error::Integrity)?;
        if owners.next().transpose()?.is_some() {
            return Err(Error::Integrity);
        }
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
            devices::collect(db, self.at, &ext, |device| self.legacy_device(&wid, device))?;
        }
        // The old Linux pairing codes and connector OAuth attempts are held
        // in process memory. Only external bot codes persist in SQLite.
        let has_device_revoked_at: bool = db
            .prepare("SELECT 1 FROM pragma_table_info('devices') WHERE name='revoked_at'")?
            .exists([])?;
        let device_revoked_filter = if has_device_revoked_at {
            " AND d.revoked_at IS NULL"
        } else {
            ""
        };
        let resources_sql = format!(
            "SELECT 'device',c.access_hash,d.id,d.version,c.access_expires_at
            FROM device_credentials c JOIN devices d ON d.id=c.device_id
            WHERE ?3='W' AND d.status='bound'{device_revoked_filter} AND c.status='active' AND c.access_expires_at>?1
            UNION ALL SELECT 'ext',e.token_hash,e.bot_id,1,253402300799000 FROM external_bots e JOIN bots b ON b.id=e.bot_id WHERE b.status='active'
            UNION ALL SELECT 'signal',e.signal_key_hash,e.bot_id,1,253402300799000 FROM external_bots e JOIN bots b ON b.id=e.bot_id WHERE b.status='active' AND e.signal_key_hash IS NOT NULL
            UNION ALL SELECT 'github',id,'github.hook:'||id,1,253402300799000 FROM personal_connector_monitors WHERE enabled=1
            UNION ALL SELECT 'ext_pair',code_hash,'ext_pair',1,expires_at FROM external_bot_pairing_codes WHERE status='pending' AND expires_at>?1
            UNION ALL SELECT 'cli_image',i.id,
                CASE
                    WHEN d.id IS NULL THEN 2
                    WHEN d.workspace_id='personal' AND d.owner_user_id='local-owner' AND length(trim(d.id))>0 THEN 1
                    ELSE 0
                END,
                1,?2
            FROM cli_agent_images i LEFT JOIN devices d ON d.id=i.device_id WHERE i.published=1
            ORDER BY 1,2"
        );
        let mut resources = db.prepare(&resources_sql)?;
        // Tickets can be reissued for old images. A single frozen base time
        // makes the projection reproducible even when collecting on restart.
        let mut rows = resources.query(params![self.at, image_deadline(self.at)?, target])?;
        while let Some(row) = rows.next()? {
            let kind = row.get::<_, String>(0)?;
            let raw = row.get::<_, String>(1)?;
            let (digest, principal) = if kind == "cli_image" {
                let device_state = row.get::<_, i64>(2)?;
                if device_state == 2 && self.skip_orphan_images {
                    continue;
                }
                // Only an original in the frozen account is routable. A
                // history locator or in-memory site is never a file ID.
                let id = Uuid::parse_str(&raw).map_err(|_| Error::Invalid)?;
                if id.is_nil() || id.to_string() != raw || device_state != 1 {
                    return Err(Error::Integrity);
                }
                let digest = hash(&raw);
                (decode(&digest)?, format!("cli_image:{digest}"))
            } else {
                let digest = match kind.as_str() {
                    "github" => decode(&hash(&raw))?,
                    "ext_pair" => {
                        decode(&raw)?;
                        decode(&self.key.routing_digest(&kind, &raw))?
                    }
                    _ => decode(&raw)?,
                };
                (digest, row.get::<_, String>(2)?)
            };
            self.stage
                .execute(
                    "INSERT INTO routes VALUES(?,?,?,?,?,0,?)",
                    params![
                        kind,
                        digest,
                        wid,
                        target,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?
                    ],
                )
                .map_err(|err| {
                    if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
                        Error::Integrity
                    } else {
                        err.into()
                    }
                })?;
            self.stage.execute(
                "INSERT INTO resources VALUES(?,?,?)",
                params![kind, digest, principal],
            )?;
            self.counts.resources += 1;
        }
        Ok(())
    }
}

/// Validate both halves against the frozen roster before reserving a batch.
/// Source::open checks the (kind,digest) primary keys on both tables.
pub(crate) fn verify_image_routes(db: &Connection, primary: Uuid) -> Result<()> {
    let primary = primary.to_string();
    let at: i64 = db.query_row(
        "SELECT verified_at FROM accounts WHERE target_wid=?",
        [&primary],
        |r| r.get(0),
    )?;
    let mut bad = db.prepare(
        "SELECT 1 FROM routes r
         LEFT JOIN accounts a ON a.target_wid=r.target_wid
         LEFT JOIN resources p USING(kind,digest)
         WHERE r.kind='cli_image' AND (
            typeof(r.digest)<>'blob' OR length(r.digest)<>32 OR a.verified_at IS NOT ?1
            OR r.target IS NOT CASE WHEN r.target_wid=?2 THEN 'W' ELSE 'N' END
            OR r.route_version IS NOT 1 OR r.session_version IS NOT 0 OR r.expires_at IS NOT ?3
            OR p.principal IS NOT ('cli_image:'||lower(hex(r.digest))))
         UNION ALL
         SELECT 1 FROM resources p WHERE p.kind='cli_image' AND NOT EXISTS(
            SELECT 1 FROM routes r WHERE r.kind=p.kind AND r.digest=p.digest)
         LIMIT 1",
    )?;
    if bad.exists(params![at, primary, image_deadline(at)?])? {
        return Err(Error::Integrity);
    }
    Ok(())
}

/// Ordered by the raw session digest in both databases. Do not retain or log
/// identifiers. Each field is part of the frozen association, including the
/// destination, so a swap between otherwise valid users changes the result.
pub(crate) type FrozenSession = (Vec<u8>, String, String, String, String, i64, i64);
pub(crate) struct SessionSet {
    rows: i64,
    digest: ring::digest::Context,
}
impl SessionSet {
    pub(crate) fn new() -> Self {
        Self {
            rows: 0,
            digest: ring::digest::Context::new(&ring::digest::SHA256),
        }
    }
    pub(crate) fn push(&mut self, row: FrozenSession) -> Result<()> {
        let (digest, _, issuer, subject, id, route_version, session_version) = &row;
        // Index::collect creates accounts and routes at version one. The
        // token's own version is preserved and may already be higher.
        if digest.len() != 32
            || issuer.is_empty()
            || subject.trim().is_empty()
            || id.trim().is_empty()
            || *route_version != 1
            || *session_version < 1
        {
            return Err(Error::Integrity);
        }
        let encoded = serde_json::to_vec(&row).map_err(|_| Error::Integrity)?;
        self.digest.update(&(encoded.len() as u64).to_be_bytes());
        self.digest.update(&encoded);
        self.rows += 1;
        Ok(())
    }
    pub(crate) fn finish(self, (routes, legacy): (i64, i64)) -> Result<[u8; 32]> {
        // Both keys are unique. The inner join must cover both full sets,
        // including unpaired routes and legacy rows with an invalid kind.
        if self.rows != routes || self.rows != legacy {
            return Err(Error::Integrity);
        }
        self.digest
            .finish()
            .as_ref()
            .try_into()
            .map_err(|_| Error::Integrity)
    }
}

/// Only stopped N databases contribute session routes. The caller has
/// checked every account against the frozen directory names, including W.
pub(crate) fn verify_session_routes(
    db: &Connection,
    primary: Uuid,
    edge: Uuid,
) -> Result<[u8; 32]> {
    let mut sessions = SessionSet::new();
    let mut pairs=db.prepare(
        "SELECT r.digest,r.target_wid,l.issuer,l.subject,l.session_id,r.route_version,r.session_version
         FROM routes r JOIN legacy l ON l.kind=r.kind AND l.digest=r.digest
         JOIN accounts a ON a.issuer=l.issuer AND a.subject=l.subject AND a.target_wid=r.target_wid
         WHERE r.kind='session' AND l.kind='session' AND r.target='N'
           AND r.target_wid NOT IN (?1,?2) AND r.route_version=a.version
           AND typeof(r.digest)='blob' AND typeof(l.digest)='blob'
           AND typeof(r.route_version)='integer' AND typeof(r.session_version)='integer'
           AND typeof(a.version)='integer' AND typeof(r.expires_at)='integer'
           AND r.expires_at>a.verified_at
         ORDER BY r.digest")?;
    let mut rows = pairs.query(params![primary.to_string(), edge.to_string()])?;
    while let Some(row) = rows.next()? {
        sessions.push((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ))?;
    }
    sessions.finish(db.query_row(
        "SELECT (SELECT count(*) FROM routes WHERE kind='session'),(SELECT count(*) FROM legacy)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

#[cfg(test)]
mod deleted_subjects_tests {
    use super::*;

    fn seed_subaccount_core(with_deleted_subjects: bool) -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE users(id TEXT PRIMARY KEY,display_name TEXT,status TEXT,created_at INTEGER,version INTEGER,nickname TEXT,email TEXT);
             CREATE TABLE workspaces(id TEXT PRIMARY KEY,core_id TEXT,singleton INTEGER,owner_user_id TEXT,name TEXT,status TEXT,created_at INTEGER,version INTEGER);
             CREATE TABLE memberships(workspace_id TEXT,user_id TEXT,status TEXT,created_at INTEGER,version INTEGER,PRIMARY KEY(workspace_id,user_id));
             CREATE TABLE external_identities(id TEXT PRIMARY KEY,user_id TEXT,protocol TEXT,issuer TEXT,subject TEXT,status TEXT,created_at INTEGER,revoked_at INTEGER);
             CREATE TABLE identity_provider(id INTEGER PRIMARY KEY,type TEXT,base_url TEXT,display_name TEXT,external_identity_id TEXT,connected INTEGER,version INTEGER);
             CREATE TABLE devices(id TEXT PRIMARY KEY,status TEXT,version INTEGER,workspace_id TEXT,owner_user_id TEXT,revoked_at INTEGER);
             CREATE TABLE device_credentials(device_id TEXT PRIMARY KEY,status TEXT,access_expires_at INTEGER,access_hash TEXT);
             CREATE TABLE bots(id TEXT PRIMARY KEY,status TEXT);
             CREATE TABLE external_bots(bot_id TEXT PRIMARY KEY,token_hash TEXT,signal_key_hash TEXT);
             CREATE TABLE personal_connector_monitors(id TEXT PRIMARY KEY,enabled INTEGER NOT NULL);
             CREATE TABLE external_bot_pairing_codes(code_hash TEXT PRIMARY KEY,status TEXT,expires_at INTEGER);
             CREATE TABLE cli_agent_images(id TEXT PRIMARY KEY,device_id TEXT NOT NULL,published INTEGER NOT NULL);
             INSERT INTO users VALUES('local-owner','Owner','active',1,1,NULL,NULL);
             INSERT INTO workspaces VALUES('personal','core-1',1,'local-owner','Personal','active',1,1);
             INSERT INTO memberships VALUES('personal','local-owner','active',1,1);
             INSERT INTO external_identities VALUES('ext-1','local-owner','native-v1','https://issuer.test','sub-1','active',1,NULL);
             INSERT INTO identity_provider VALUES(1,'nex-user','https://issuer.test','Nex','ext-1',1,1);",
        )
        .unwrap();
        if with_deleted_subjects {
            db.execute_batch(
                "CREATE TABLE deleted_subjects(issuer TEXT NOT NULL,subject TEXT NOT NULL,deleted_at INTEGER NOT NULL,PRIMARY KEY(issuer,subject));",
            )
            .unwrap();
        }
        db
    }

    #[test]
    fn subaccount_without_deleted_subjects_table_extracts_owner() {
        let db = seed_subaccount_core(false);
        let issuer = "https://issuer.test";
        let account_hash = hash(&serde_json::to_string(&(issuer, "sub-1")).unwrap());
        let wid = Uuid::new_v4();
        let account = Frozen {
            path: Path::new("unused"),
            target: wid,
            account: &account_hash,
        };
        let key = Key::new(&[9u8; 32]).unwrap();
        let stage = unified_index(&db, &account, issuer, 1_700_000_000_000, &key).unwrap();
        let (stored_issuer, stored_subject, stored_wid): (String, String, String) = stage
            .query_row(
                "SELECT issuer, subject, target_wid FROM accounts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(stored_issuer, issuer);
        assert_eq!(stored_subject, "sub-1");
        assert_eq!(stored_wid, wid.to_string());
    }

    #[test]
    fn deleted_subjects_table_still_rejects_deleted_owner() {
        let db = seed_subaccount_core(true);
        let issuer = "https://issuer.test";
        let account_hash = hash(&serde_json::to_string(&(issuer, "sub-1")).unwrap());
        let wid = Uuid::new_v4();
        let account = Frozen {
            path: Path::new("unused"),
            target: wid,
            account: &account_hash,
        };
        let key = Key::new(&[9u8; 32]).unwrap();

        // Present but empty deleted_subjects allows extraction.
        let stage = unified_index(&db, &account, issuer, 1_700_000_000_000, &key).unwrap();
        let subject: String = stage
            .query_row("SELECT subject FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(subject, "sub-1");

        // Matching deleted_subjects entry is strictly rejected.
        db.execute(
            "INSERT INTO deleted_subjects(issuer, subject, deleted_at) VALUES(?1, 'sub-1', 42)",
            [issuer],
        )
        .unwrap();
        assert_eq!(
            unified_index(&db, &account, issuer, 1_700_000_000_000, &key).err(),
            Some(Error::Integrity)
        );
    }

    #[test]
    fn revoked_bound_device_is_excluded_and_unified_index_skips_orphan_cli_images() {
        let db = seed_subaccount_core(false);
        let issuer = "https://issuer.test";
        let account_hash = hash(&serde_json::to_string(&(issuer, "sub-1")).unwrap());
        let wid = Uuid::new_v4();
        let account = Frozen {
            path: Path::new("unused"),
            target: wid,
            account: &account_hash,
        };
        let key = Key::new(&[9u8; 32]).unwrap();
        let at = 1_700_000_000_000i64;
        let active_hash = hash("active-device-token");
        let revoked_hash = hash("revoked-device-token");
        let valid_image = Uuid::new_v4().to_string();
        let orphan_image = Uuid::new_v4().to_string();

        db.execute_batch(&format!(
            "INSERT INTO devices VALUES
                ('dev-ok', 'bound', 2, 'personal', 'local-owner', NULL),
                ('dev-revoked', 'bound', 2, 'personal', 'local-owner', 1699999999000);
             INSERT INTO device_credentials VALUES
                ('dev-ok', 'active', 4102444800000, '{active_hash}'),
                ('dev-revoked', 'active', 4102444800000, '{revoked_hash}');
             INSERT INTO cli_agent_images VALUES
                ('{valid_image}', 'dev-ok', 1),
                ('{orphan_image}', 'deleted-device', 1);"
        ))
        .unwrap();

        let stage = unified_index(&db, &account, issuer, at, &key).unwrap();
        let devices: Vec<String> = stage
            .prepare("SELECT principal FROM resources WHERE kind='device' ORDER BY principal")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(devices, vec!["dev-ok".to_owned()]);

        let images: Vec<String> = stage
            .prepare("SELECT principal FROM resources WHERE kind='cli_image' ORDER BY principal")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(images, vec![format!("cli_image:{}", hash(&valid_image))]);

        // A published image referencing an existing foreign-owned device is still rejected.
        let foreign_image = Uuid::new_v4().to_string();
        db.execute_batch(&format!(
            "INSERT INTO devices VALUES('dev-foreign', 'bound', 1, 'other-ws', 'local-owner', NULL);
             INSERT INTO cli_agent_images VALUES('{foreign_image}', 'dev-foreign', 1);"
        ))
        .unwrap();
        assert_eq!(
            unified_index(&db, &account, issuer, at, &key).err(),
            Some(Error::Integrity)
        );
    }
}
