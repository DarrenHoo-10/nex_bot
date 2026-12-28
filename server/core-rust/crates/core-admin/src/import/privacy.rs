//! A successful legacy replay leaves the encrypted journal in place. Never
//! unlink or replay it in the importer. Check every record against core.db.
use super::*;
use core_domain::domains::memory::{ForgetPlan, JournalEntry};
use rusqlite::Connection;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Read;

#[derive(Clone, Copy)]
pub(super) enum Journal<'a> {
    Sibling,
    Public,
    Verified(Option<&'a str>),
}

pub(super) fn check(
    db: &Connection,
    file: &Snapshot<'_>,
    secrets: Option<&Secrets>,
    journal: Journal<'_>,
) -> Result<()> {
    if !file.tables.iter().any(|m| {
        matches!(
            m.source,
            "memory_forget_rules" | "agent_messages" | "runtime_sessions"
        )
    }) {
        return Ok(());
    }
    match journal {
        Journal::Public => Ok(()),
        Journal::Sibling => {
            verify_forget_state(db, file.path.parent().ok_or(Error::Source)?, secrets)
        }
        Journal::Verified(content) => verify_content(db, secrets, content),
    }
}

/// Offline callers without a cut manifest still verify the companion file.
pub fn verify_forget_state(db: &Connection, dir: &Path, secrets: Option<&Secrets>) -> Result<()> {
    let path = dir.join("forget-journal.json");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => verify_content(db, secrets, None),
        Err(_) => Err(Error::Source),
        Ok(_) => {
            let mut encoded = zeroize::Zeroizing::new(String::new());
            source::regular_file(&path)?.read_to_string(&mut encoded)?;
            verify_content(db, secrets, Some(&encoded))
        }
    }
}

/// Node serializes the same plan into SQLite and the authenticated journal.
/// Preserve field presence through comparison, including omitted arrays in
/// older generations and the retired search engine fields.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyPlan {
    documents: Vec<String>,
    messages: Vec<String>,
    tasks: Vec<String>,
    bots: Vec<String>,
    selector_hash: String,
    revision: String,
    #[serde(default, deserialize_with = "array")]
    memories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    workspace_memories: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    kb_books: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    matched_kb_books: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    sources: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    banks: Option<Vec<String>>,
    #[serde(default, deserialize_with = "array")]
    hashes: Option<Vec<String>>,
}

fn array<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(d).map(Some)
}

impl LegacyPlan {
    fn into_current(self) -> ForgetPlan {
        ForgetPlan {
            documents: self.documents,
            messages: self.messages,
            tasks: self.tasks,
            bots: self.bots,
            selector_hash: self.selector_hash,
            revision: self.revision,
            memories: self.memories.unwrap_or_default(),
            workspace_memories: self.workspace_memories.unwrap_or_default(),
            kb_books: self.kb_books.unwrap_or_default(),
            matched_kb_books: self.matched_kb_books,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    id: String,
    plan: LegacyPlan,
}

fn has_rules(db: &Connection) -> Result<bool> {
    Ok(db.prepare("SELECT 1 FROM pragma_table_list WHERE schema='main' AND type='table' AND name='memory_forget_rules'")?.exists([])?)
}

/// A missing journal is only consistent with a snapshot containing no rules.
pub(super) fn unjournaled_rules(db: &Connection) -> Result<u64> {
    if !has_rules(db)? {
        return Ok(0);
    }
    Ok(
        db.query_row("SELECT count(*) FROM main.memory_forget_rules", [], |r| {
            r.get(0)
        })?,
    )
}

/// Remove each exact ID once. Unmatched database rows and journal entries
/// both block import, even when their counts happen to be identical.
pub(super) fn audit_journal(
    db: &Connection,
    secrets: Option<&Secrets>,
    encoded: &str,
) -> Result<(Vec<JournalEntry>, u64)> {
    let records = secrets.ok_or(Error::Key)?.journal_records(encoded)?;
    if !has_rules(db)? {
        return Err(Error::Integrity);
    }
    let mut pending = BTreeMap::new();
    for record in &records {
        if record.id.trim().is_empty()
            || record.plan.revision.trim().is_empty()
            || record.plan.selector_hash.trim().is_empty()
            || pending.insert(record.id.as_str(), &record.plan).is_some()
        {
            return Err(Error::Invalid);
        }
    }
    let mut stmt = db.prepare(
        "SELECT id,status,selector_hash,plan_json,completed_at FROM main.memory_forget_rules",
    )?;
    let mut rows = stmt.query([])?;
    let mut unfinished = 0;
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str().map_err(|_| Error::Invalid)?;
        let Some(plan) = pending.remove(id) else {
            unfinished += 1;
            continue;
        };
        if row.get_ref(1)?.as_str().ok() != Some("completed")
            || row.get::<_, Option<i64>>(4)?.is_none()
        {
            unfinished += 1;
            continue;
        }
        let stored: LegacyPlan =
            serde_json::from_str(row.get_ref(3)?.as_str().map_err(|_| Error::Invalid)?)
                .map_err(|_| Error::Invalid)?;
        if row.get_ref(2)?.as_str().ok() != Some(plan.selector_hash.as_str()) || &stored != plan {
            return Err(Error::Integrity);
        }
    }
    unfinished += pending.len() as u64;
    if unfinished != 0 {
        return Ok((Vec::new(), unfinished));
    }
    Ok((
        records
            .into_iter()
            .map(|record| JournalEntry {
                id: record.id,
                plan: record.plan.into_current(),
            })
            .collect(),
        0,
    ))
}

pub(super) fn verified_entries(
    db: &Connection,
    secrets: Option<&Secrets>,
    encoded: Option<&str>,
) -> Result<Vec<JournalEntry>> {
    let (entries, unfinished) = match encoded {
        Some(log) => audit_journal(db, secrets, log)?,
        None => (Vec::new(), unjournaled_rules(db)?),
    };
    if unfinished != 0 {
        return Err(Error::Integrity);
    }
    Ok(entries)
}

fn verify_content(db: &Connection, secrets: Option<&Secrets>, encoded: Option<&str>) -> Result<()> {
    verified_entries(db, secrets, encoded).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_requires_authenticated_and_completed_replay_before_import() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY,status TEXT,selector_hash TEXT,plan_json TEXT,completed_at INTEGER);INSERT INTO memory_forget_rules(id,status) VALUES('f','pending')").unwrap();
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
        let plan = serde_json::json!({"documents":[],"messages":[],"tasks":[],"bots":[],"selectorHash":"s","revision":"r"});
        let encoded = core_domain::legacy_crypto::WorkspaceCipher::from_root(&[9; 32], None)
            .unwrap()
            .encrypt_json(&serde_json::json!([{"id":"f","plan":plan}]))
            .unwrap();
        std::fs::write(&path, encoded).unwrap();
        assert_eq!(check(), Err(Error::Integrity));
        db.execute(
            "INSERT INTO memory_forget_rules VALUES('f','completed','s',?,1)",
            [plan.to_string()],
        )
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

    #[test]
    fn authenticated_entries_retain_the_entire_plan_and_reject_unreplayed_generations() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE memory_forget_rules(id TEXT PRIMARY KEY, status TEXT, selector_hash TEXT, plan_json TEXT, completed_at INTEGER)").unwrap();
        let secrets = Secrets::from_root(&[19; 32], None).unwrap();
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[19; 32], None).unwrap();
        let plan = serde_json::json!({"documents":["redacted-doc"],"messages":["redacted-message"],"tasks":["task"],"bots":[],
            "workspaceMemories":["note"],"kbBooks":["book"],"matchedKbBooks":[],"sources":["source"],"banks":["bank"],"hashes":["proof"],
            "selectorHash":"selector","revision":"version"});
        let record = serde_json::json!({"id":"rule","plan":plan});
        let sealed = cipher.encrypt_json(&[&record]).unwrap();
        let verify = |bytes: &str| verified_entries(&db, Some(&secrets), Some(bytes));
        assert!(matches!(verify(&sealed), Err(Error::Integrity)));
        db.execute(
            "INSERT INTO memory_forget_rules VALUES('rule','completed','selector',?,10)",
            [plan.to_string()],
        )
        .unwrap();
        let entries = verify(&sealed).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "rule");
        assert_eq!(entries[0].plan.workspace_memories, ["note"]);
        assert_eq!(entries[0].plan.messages, ["redacted-message"]);
        assert!(entries[0].plan.matched_books().is_empty());
        for field in [
            "revision",
            "messages",
            "hashes",
            "matchedKbBooks",
            "unknown",
        ] {
            let mut different = record.clone();
            different["plan"][field] = if field == "revision" {
                serde_json::json!("changed")
            } else {
                serde_json::json!(["different"])
            };
            let error = verify(&cipher.encrypt_json(&[different]).unwrap())
                .err()
                .unwrap();
            assert!(matches!(error, Error::Integrity | Error::Invalid));
            assert!(!error.to_string().contains("redacted"));
        }
        assert!(matches!(
            verify(&cipher.encrypt_json(&[&record, &record]).unwrap()),
            Err(Error::Invalid)
        ));
        assert!(matches!(
            verified_entries(&db, None, Some(&sealed)),
            Err(Error::Key)
        ));
        assert!(matches!(verify("damaged"), Err(Error::Key)));
        db.execute_batch("UPDATE memory_forget_rules SET completed_at=NULL")
            .unwrap();
        assert!(matches!(verify(&sealed), Err(Error::Integrity)));
        db.execute_batch("UPDATE memory_forget_rules SET status='unexpected',completed_at=1")
            .unwrap();
        assert!(matches!(verify(&sealed), Err(Error::Integrity)));
        assert!(matches!(
            verified_entries(&db, None, None),
            Err(Error::Integrity)
        ));
    }

    #[test]
    fn exact_rule_sets_include_legacy_fields_and_reject_ambiguous_or_corrupt_rows() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE memory_forget_rules(id TEXT,status TEXT,selector_hash TEXT,plan_json TEXT,completed_at INTEGER)").unwrap();
        let key = Secrets::from_root(&[13; 32], None).unwrap();
        let cipher =
            core_domain::legacy_crypto::WorkspaceCipher::from_root(&[13; 32], None).unwrap();
        let plan = serde_json::json!({"documents":[],"tasks":[],"messages":[],"bots":[],"selectorHash":"sample",
            "revision":"revision","banks":["legacy"],"sources":[],"hashes":[]});
        let records = ["first", "second"].map(|id| serde_json::json!({"id":id,"plan":plan}));
        let check = |records: &[serde_json::Value]| {
            let encoded = cipher.encrypt_json(records).unwrap();
            verified_entries(&db, Some(&key), Some(&encoded))
        };
        assert!(check(&[]).unwrap().is_empty());
        for id in ["second", "first"] {
            db.execute(
                "INSERT INTO memory_forget_rules VALUES(?1,'completed','sample',?2,2)",
                rusqlite::params![id, plan.to_string()],
            )
            .unwrap();
        }
        assert_eq!(check(&records).unwrap().len(), 2);
        assert!(verified_entries(&db, Some(&key), None).is_err());
        assert!(check(&[]).is_err());
        assert!(check(&records[..1]).is_err());
        let mut swapped = records.clone();
        swapped[1]["id"] = serde_json::json!("previous");
        assert!(check(&swapped).is_err());
        assert!(check(&[records[0].clone(), records[0].clone()]).is_err());
        for field in [
            "banks",
            "hashes",
            "sources",
            "workspaceMemories",
            "matchedKbBooks",
            "memories",
            "kbBooks",
        ] {
            let mut changed = records.clone();
            changed[0]["plan"][field] = serde_json::json!(["different"]);
            assert!(check(&changed).is_err());
        }
        for change in [
            "UPDATE memory_forget_rules SET selector_hash='wrong'",
            "UPDATE memory_forget_rules SET completed_at=NULL",
            "UPDATE memory_forget_rules SET plan_json='{}'",
            "UPDATE memory_forget_rules SET plan_json='damaged'",
            "UPDATE memory_forget_rules SET plan_json=json_set(plan_json,'$.memories',json('[]'))",
            "UPDATE memory_forget_rules SET plan_json=json_set(plan_json,'$.unknown',json('[]'))",
            "UPDATE memory_forget_rules SET id='first'",
            "INSERT INTO memory_forget_rules SELECT * FROM memory_forget_rules LIMIT 1",
        ] {
            db.execute_batch("SAVEPOINT edit").unwrap();
            db.execute_batch(change).unwrap();
            assert!(check(&records).is_err());
            db.execute_batch("ROLLBACK TO edit; RELEASE edit").unwrap();
        }
    }
}
