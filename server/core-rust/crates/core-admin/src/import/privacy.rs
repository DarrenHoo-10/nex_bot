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
    secrets.ok_or(Error::Key)?.open(&encoded, |clear| {
        #[derive(serde::Deserialize)]
        struct Record<'a> {
            id: &'a str,
        }
        let records: Vec<Record<'_>> = serde_json::from_str(clear).map_err(|_| Error::Invalid)?;
        let mut done =
            db.prepare("SELECT 1 FROM memory_forget_rules WHERE id=? AND status='completed'")?;
        for record in records {
            if record.id.is_empty() || !done.exists([record.id])? {
                return Err(Error::Integrity);
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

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
        let mut data = br#"[{"id":"f","plan":{}}]"#.to_vec();
        let nonce = [8; 12];
        LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[9; 32]).unwrap())
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut data)
            .unwrap();
        std::fs::write(&path, STANDARD.encode([nonce.as_slice(), &data].concat())).unwrap();
        assert_eq!(check(), Err(Error::Integrity));
        db.execute_batch("INSERT INTO memory_forget_rules VALUES('f','completed')")
            .unwrap();
        assert_eq!(check(), Ok(()));
        assert_eq!(verify_forget_state(&db, &dir, None), Err(Error::Key));
        std::fs::write(&path, "damaged").unwrap();
        assert_eq!(check(), Err(Error::Key));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
