//! A successful legacy replay leaves the encrypted journal in place. Never
//! unlink or replay it in the importer. Check every record against core.db.
use super::*;
use rusqlite::Connection;
use std::io::Read;

pub(super) fn preflight(
    db: &Connection,
    file: &Snapshot<'_>,
    secrets: Option<&Secrets>,
) -> Result<()> {
    if file.tables.iter().any(|m| {
        matches!(
            m.source,
            "memory_forget_rules" | "agent_messages" | "runtime_sessions"
        )
    }) {
        verify_forget_state(db, file.path.parent().ok_or(Error::Source)?, secrets)?;
    }
    Ok(())
}

/// Group 9 calls this on the workspace before freeze, then Plan repeats the
/// check on the backup and its companion journal before loading and sealing.
pub fn verify_forget_state(db: &Connection, dir: &Path, secrets: Option<&Secrets>) -> Result<()> {
    let rules = db
        .prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='memory_forget_rules'")?
        .exists([])?;
    if rules
        && db
            .prepare("SELECT 1 FROM memory_forget_rules WHERE status IS NOT 'completed'")?
            .exists([])?
    {
        return Err(Error::Integrity);
    }
    let path = dir.join("forget-journal.json");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(Error::Source),
        Ok(_) if !rules => return Err(Error::Integrity),
        Ok(_) => (),
    }
    let mut encoded = zeroize::Zeroizing::new(String::new());
    source::regular_file(&path)?.read_to_string(&mut encoded)?;
    let ids = secrets.ok_or(Error::Key)?.journal_ids(&encoded)?;
    let mut done =
        db.prepare("SELECT 1 FROM memory_forget_rules WHERE id=? AND status='completed'")?;
    for id in ids {
        if !done.exists([id])? {
            return Err(Error::Integrity);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_requires_authenticated_and_completed_replay_before_import() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,status TEXT);INSERT INTO memory_forget_rules VALUES('f','pending')").unwrap();
        let dir = std::env::temp_dir().join(format!("g3-journal-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("forget-journal.json");
        let secrets = Secrets::from_root(&[9; 32], None).unwrap();
        let check = || verify_forget_state(&db, &dir, Some(&secrets));
        assert_eq!(check(), Err(Error::Integrity));
        db.execute_batch("UPDATE memory_forget_rules SET status='cleaning'")
            .unwrap();
        assert_eq!(check(), Err(Error::Integrity));
        db.execute_batch("DELETE FROM memory_forget_rules").unwrap();
        assert_eq!(check(), Ok(()));
        let encoded = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[9; 32], None)
            .unwrap()
            .encrypt(r#"[{"id":"f","plan":{}}]"#)
            .unwrap();
        std::fs::write(&path, encoded).unwrap();
        assert_eq!(check(), Err(Error::Integrity));
        db.execute_batch("INSERT INTO memory_forget_rules VALUES('f','completed')")
            .unwrap();
        assert_eq!(check(), Ok(()));
        assert_eq!(verify_forget_state(&db, &dir, None), Err(Error::Key));
        let missing_plan = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[9; 32], None)
            .unwrap()
            .encrypt(r#"[{"id":"f"}]"#)
            .unwrap();
        std::fs::write(&path, missing_plan).unwrap();
        assert_eq!(check(), Err(Error::Invalid));
        std::fs::write(&path, "damaged").unwrap();
        assert_eq!(check(), Err(Error::Key));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
