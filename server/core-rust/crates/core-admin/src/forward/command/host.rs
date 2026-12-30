use super::{
    Selection, files, private,
    snapshot::{SnapshotError, sha256_bytes},
};
use core_domain::site::config::ISSUER;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, SnapshotError>;

fn read_private(path: &Path) -> Result<Vec<u8>> {
    private(path, false)?;
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| SnapshotError::Permission)?
        .take(513)
        .read_to_end(&mut data)
        .map_err(|_| SnapshotError::Io)?;
    if data.len() > 512 {
        return Err(SnapshotError::Integrity);
    }
    Ok(data)
}

fn map_sqlite_err(err: rusqlite::Error) -> SnapshotError {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => SnapshotError::Busy,
        _ => SnapshotError::Database,
    }
}

fn live(dir: &Path) -> Result<Connection> {
    let path = dir.join("core.db");
    files::live_database(&path).map_err(|_| SnapshotError::Permission)?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(map_sqlite_err)?;
    db.busy_timeout(std::time::Duration::from_millis(200))
        .map_err(map_sqlite_err)?;
    db.execute_batch("BEGIN").map_err(map_sqlite_err)?;
    Ok(db)
}

fn reject_deleted(db: &Connection, subject: &str) -> Result<()> {
    let deleted: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.deleted_subjects WHERE issuer=?1 AND subject=?2)",
            [ISSUER, subject],
            |r| r.get(0),
        )
        .map_err(map_sqlite_err)?;
    if deleted {
        return Err(SnapshotError::UnfinishedPrivacy);
    }
    Ok(())
}

impl Selection {
    pub(super) fn verify_registry(&self, subject: &str) -> Result<()> {
        let legacy = live(&self.data)?;
        reject_deleted(&legacy, subject)?;
        let pin = self.data.join(".nex-root-host-pin");
        let pinned = files::armed(&pin).map_err(|_| SnapshotError::Permission)?;
        let configured = std::env::var_os("NEX_CORE_CDC_ROOT_HOST_DIR").filter(|v| !v.is_empty());
        let Some(dir) = configured.map(PathBuf::from) else {
            if pinned
                || files::armed(&self.data.join(".nex-handoff-fence"))
                    .map_err(|_| SnapshotError::Permission)?
            {
                return Err(SnapshotError::Permission);
            }
            return Ok(());
        };
        super::sync::directory(&dir).map_err(|_| SnapshotError::Permission)?;
        if !pinned || dir.starts_with(&self.data) || self.data.starts_with(&dir) {
            return Err(SnapshotError::Permission);
        }
        let manifest = read_private(&dir.join(".nex-root-host-ready"))?;
        let mut bytes = dir
            .to_str()
            .ok_or(SnapshotError::InvalidInput)?
            .as_bytes()
            .to_vec();
        bytes.push(0);
        bytes.extend_from_slice(&manifest);
        if read_private(&pin)? != format!("{}\n", sha256_bytes(&bytes)).as_bytes() {
            return Err(SnapshotError::Permission);
        }
        let line = std::str::from_utf8(&manifest)
            .ok()
            .and_then(|s| s.strip_suffix('\n'))
            .ok_or(SnapshotError::Integrity)?;
        let parts: Vec<_> = line.split(' ').collect();
        let [
            "nex-root-host-v1",
            root_key,
            public_id,
            issuer_hash,
            deleted_hash,
            routing_hash,
        ] = parts.as_slice()
        else {
            return Err(SnapshotError::Integrity);
        };
        if ![root_key, deleted_hash, routing_hash]
            .iter()
            .all(|s| super::progress::valid_hex(s, 64))
            || *issuer_hash != sha256_bytes(ISSUER.as_bytes())
            || self.primary != (*root_key == self.workspace_key)
        {
            return Err(SnapshotError::Permission);
        }
        let legacy_id: String = legacy
            .query_row(
                "SELECT core_id FROM main.workspaces WHERE id='personal'",
                [],
                |r| r.get(0),
            )
            .map_err(map_sqlite_err)?;
        let host = live(&dir)?;
        let isolated: bool = host.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.workspaces WHERE id='personal' AND core_id=?1)
             AND EXISTS(SELECT 1 FROM main.identity_provider WHERE id=1 AND connected=0 AND base_url=?2 AND external_identity_id IS NULL)
             AND NOT EXISTS(SELECT 1 FROM main.external_identities)",
            [&legacy_id[..], ISSUER], |r| r.get(0)).map_err(map_sqlite_err)?;
        if !isolated || legacy_id != *public_id {
            return Err(SnapshotError::Permission);
        }
        reject_deleted(&host, subject)
    }
}
