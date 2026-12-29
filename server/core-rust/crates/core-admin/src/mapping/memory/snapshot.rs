//! Filter the closed SQLite backup before the importer fingerprints it.
//! Keep the exact same staging file for resume. Never mutate the source or
//! call runtime projection writers in the PostgreSQL import transaction.
use crate::import::{Error, Result};
use core_domain::{
    domains::memory::{ForgetPlan, JournalEntry, scrub_decisions},
    legacy_digest::hash,
};
use rusqlite::{Connection, config::DbConfig, params};
use std::collections::BTreeSet;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct MemoryPreparation {
    pub documents: usize,
    pub notes: usize,
    pub memories: usize,
    pub episodes: usize,
    pub vectors: usize,
    pub chunks: usize,
    pub mirrors: usize,
}

/// Use an empty, private staging database. Include any verified, decrypted
/// journal generations newer than the database backup in the same pass.
pub fn prepare_memory_snapshot(
    source: &Connection,
    staging: &mut Connection,
    journal: &[JournalEntry],
) -> Result<MemoryPreparation> {
    if !staging.is_autocommit()
        || staging
            .prepare("SELECT 1 FROM main.sqlite_schema UNION ALL SELECT 1 FROM temp.sqlite_schema")?
            .exists([])?
    {
        return Err(Error::Integrity);
    }
    rusqlite::backup::Backup::new(source, staging)?.run_to_completion(
        128,
        std::time::Duration::from_millis(10),
        None,
    )?;
    staging.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON",
    )?;
    // Legacy sync, index and privacy triggers must not emit events or
    // rebuild valid vectors while preparing an offline backup.
    let triggers = DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER;
    let original = staging.db_config(triggers)?;
    staging.set_db_config(triggers, false)?;
    let outcome = prepare(staging, journal);
    staging.set_db_config(triggers, original)?;
    outcome
}

fn has(db: &Connection, name: &str) -> Result<bool> {
    match db.query_row("SELECT coalesce((SELECT type FROM pragma_table_list WHERE schema='main' AND name=?),'')",[name],|r|r.get::<_,String>(0))?.as_str(){
        "table"=>Ok(true),
        ""=>Ok(false),
        _=>Err(Error::Integrity)
    }
}

fn seed(db: &Connection, plan: &ForgetPlan, open: bool) -> Result<()> {
    let mut insert = db.prepare_cached("INSERT OR IGNORE INTO temp.d27_hidden VALUES(?,?)")?;
    for (kind, ids) in [
        ("doc", &plan.documents),
        ("task", &plan.tasks),
        ("msg", &plan.messages),
        ("memory", &plan.memories),
        ("note", &plan.workspace_memories),
    ] {
        for id in ids {
            insert.execute([kind, id])?;
        }
    }
    // A completed erasure does not invalidate unrelated, later bot activity.
    if open {
        for bot in &plan.bots {
            insert.execute(["bot", bot])?;
        }
    }
    Ok(())
}

fn prepare(staging: &mut Connection, journal: &[JournalEntry]) -> Result<MemoryPreparation> {
    let tx = staging.transaction()?;
    tx.execute_batch("CREATE TEMP TABLE d27_hidden(kind TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(kind,id)) WITHOUT ROWID;
       CREATE TEMP TABLE d27_changed(id TEXT PRIMARY KEY) WITHOUT ROWID;")?;
    {
        let mut rules = tx.prepare("SELECT plan_json,status FROM main.memory_forget_rules")?;
        let mut rows = rules.query([])?;
        while let Some(row) = rows.next()? {
            let plan: ForgetPlan =
                serde_json::from_str(&row.get::<_, String>(0)?).map_err(|_| Error::Invalid)?;
            seed(&tx, &plan, row.get::<_, String>(1)? != "completed")?;
        }
    }
    for entry in journal {
        let previous: Option<(String, String)> = tx
            .prepare_cached("SELECT plan_json,status FROM main.memory_forget_rules WHERE id=?")?
            .query_map([&entry.id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .next()
            .transpose()?;
        if let Some((raw, _)) = previous {
            let stored: ForgetPlan = serde_json::from_str(&raw).map_err(|_| Error::Invalid)?;
            if serde_json::json!(stored) != serde_json::json!(entry.plan) {
                return Err(Error::Integrity);
            }
        } else {
            seed(&tx, &entry.plan, true)?;
            tx.execute("INSERT INTO main.memory_forget_rules(id,selector_hash,plan_json,status,created_at) VALUES(?,?,?,'pending',0)",
                params![entry.id,entry.plan.selector_hash,serde_json::json!(entry.plan).to_string()])?;
        }
    }
    tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'task',task_id FROM main.memory_forgotten_tasks;
        INSERT OR IGNORE INTO temp.d27_hidden SELECT 'doc',id FROM main.memory_documents WHERE status<>'active';
        INSERT OR IGNORE INTO temp.d27_hidden SELECT 'note',id FROM main.workspace_memories WHERE status='deleted' OR source_ref LIKE 'forgotten:%';
        INSERT OR IGNORE INTO temp.d27_hidden SELECT 'memory',id FROM main.assistant_memories WHERE status<>'active';")?;
    if has(&tx, "kb_books")? {
        tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'doc',d.id FROM main.memory_documents d
            WHERE d.book_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM main.kb_books b WHERE b.id=d.book_id AND b.status='active')")?;
    }
    if has(&tx, "bots")? {
        tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'removed_bot',id FROM main.bots WHERE status='deleted';
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'bot',id FROM temp.d27_hidden WHERE kind='removed_bot';
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'doc',id FROM main.memory_documents WHERE scope='bot' AND bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='removed_bot');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'note',id FROM main.workspace_memories WHERE scope='bot' AND bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='removed_bot');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'memory',id FROM main.assistant_memories WHERE bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='removed_bot')")?;
    }
    if has(&tx, "message_deletion_jobs")? {
        tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'msg',v.value FROM main.message_deletion_jobs j,json_each(j.message_ids) v WHERE j.completed_at IS NULL")?;
    }
    if has(&tx, "agent_messages")? {
        if has(&tx, "conversations")? {
            tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'msg',id FROM main.agent_messages WHERE conversation_id IN (SELECT id FROM main.conversations WHERE status='deleted');
                INSERT OR IGNORE INTO temp.d27_hidden SELECT 'episode',id FROM main.conversation_episodes WHERE conversation_id IN (SELECT id FROM main.conversations WHERE status='deleted')")?;
        }
        tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'msg',id FROM main.agent_messages
            WHERE deleted_at IS NOT NULL OR content='[已遗忘]' OR task_id IN (SELECT id FROM temp.d27_hidden WHERE kind='task');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'task',task_id FROM main.agent_messages
            WHERE task_id IS NOT NULL AND id IN (SELECT id FROM temp.d27_hidden WHERE kind='msg');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'episode',e.id FROM main.conversation_episodes e
             JOIN main.agent_messages m ON m.conversation_id=e.conversation_id AND m.created_at BETWEEN e.started_at AND e.ended_at
             WHERE m.id IN (SELECT id FROM temp.d27_hidden WHERE kind='msg');
            WITH originals AS (
              SELECT refs_json FROM main.assistant_memories UNION ALL SELECT refs_json FROM main.assistant_memory_versions
            ), refs AS (
              SELECT DISTINCT json_extract(r.value,'$.id') AS id FROM originals o,json_each(o.refs_json) r WHERE r.type='object'
            )
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'msg',r.id FROM refs r WHERE r.id IS NOT NULL
              AND NOT EXISTS(SELECT 1 FROM main.agent_messages m WHERE m.id=r.id)
              AND NOT (substr(r.id,1,8)='episode:' AND EXISTS(SELECT 1 FROM main.conversation_episodes e WHERE e.id=substr(r.id,9)))")?;
    }
    if has(&tx, "tool_calls")? {
        tx.execute_batch("INSERT OR IGNORE INTO temp.d27_hidden SELECT 'call',id FROM main.tool_calls WHERE task_id IN (SELECT id FROM temp.d27_hidden WHERE kind='task');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'doc',memory_document_id FROM main.memory_write_receipts WHERE tool_call_id IN (SELECT id FROM temp.d27_hidden WHERE kind='call');
            INSERT OR IGNORE INTO temp.d27_hidden SELECT 'doc',id FROM main.memory_documents WHERE json_extract(source_json,'$.callId') IN (SELECT id FROM temp.d27_hidden WHERE kind='call')")?;
    }
    tx.execute_batch(include_str!("withdrawals.sql"))?;
    tx.execute_batch("DELETE FROM main.assistant_working_notes WHERE task_id IN (SELECT id FROM temp.d27_hidden WHERE kind='task')
        OR bot_id IN (SELECT id FROM temp.d27_hidden WHERE kind='bot');
        DELETE FROM main.assistant_topic_moves WHERE topic_id IN (SELECT id FROM temp.d27_hidden WHERE kind='memory')")?;
    let mut report = MemoryPreparation {
        mirrors: prune_mirrors(&tx)?,
        ..Default::default()
    };
    let empty = hash("");
    // Legacy storage_key is UNIQUE. Retain distinct non-addressable keys
    // in staging only. The PostgreSQL mapping discards them on deleted rows.
    report.documents=tx.execute("UPDATE main.memory_documents SET title='[已遗忘]',summary='',page_slug=NULL,book_id=NULL,page_order=0,access_level='L3',
        storage_key='forgotten:'||rowid,status='deleted',source_json='{}',content_hash=? WHERE id IN (SELECT id FROM temp.d27_hidden WHERE kind='doc')",[&empty])?;
    tx.execute("UPDATE main.memory_content SET content='' WHERE document_id IN (SELECT id FROM temp.d27_hidden WHERE kind='doc')",[])?;
    tx.execute("UPDATE main.memory_document_versions SET title='[已遗忘]',content='',content_hash=? WHERE document_id IN (SELECT id FROM temp.d27_hidden WHERE kind='doc')",[&empty])?;
    report.notes=tx.execute("UPDATE main.workspace_memories SET title='[已遗忘]',content='',tags_json='[]',status='deleted',source_ref='',content_hash=? WHERE id IN (SELECT id FROM temp.d27_hidden WHERE kind='note')",[&empty])?;
    tx.execute("UPDATE main.workspace_memory_versions SET title='[已遗忘]',content='',tags_json='[]',content_hash=? WHERE memory_id IN (SELECT id FROM temp.d27_hidden WHERE kind='note')",[&empty])?;
    report.memories=tx.execute("UPDATE main.assistant_memories SET status=CASE WHEN status='active' THEN 'deleted' ELSE status END,title='[已遗忘]',content='',refs_json='[]' WHERE id IN (SELECT id FROM temp.d27_hidden WHERE kind='memory')",[])?;
    tx.execute("UPDATE main.assistant_memory_versions SET content='',refs_json='[]' WHERE id IN (SELECT id FROM temp.d27_hidden WHERE kind='memory')",[])?;
    tx.execute("UPDATE main.assistant_topics SET summary='',indexed_title=NULL,indexed_summary=NULL,anchor='',aliases_json='[]' WHERE topic_id IN (SELECT id FROM temp.d27_hidden WHERE kind='memory')",[])?;
    report.episodes=tx.execute("DELETE FROM main.conversation_episodes WHERE id IN (SELECT id FROM temp.d27_hidden WHERE kind='episode')",[])?;
    filter_vectors(&tx, &mut report)?;
    tx.execute_batch("DROP TABLE temp.d27_hidden; DROP TABLE temp.d27_changed;")?;
    if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(Error::Integrity);
    }
    tx.commit()?;
    Ok(report)
}

fn filter_vectors(tx: &Connection, r: &mut MemoryPreparation) -> Result<()> {
    tx.execute_batch("CREATE TEMP TABLE d27_live(kind TEXT,id TEXT,PRIMARY KEY(kind,id)) WITHOUT ROWID;
      INSERT INTO temp.d27_live SELECT 'document',d.id FROM main.memory_documents d
         JOIN main.memory_content c ON c.document_id=d.id
         WHERE d.status='active' AND NOT EXISTS(SELECT 1 FROM temp.d27_changed x WHERE x.id=d.id);
      INSERT INTO temp.d27_live SELECT 'workspace_memory',id FROM main.workspace_memories WHERE status='active';
      INSERT INTO temp.d27_live SELECT 'memory',id FROM main.assistant_memories WHERE status='active';
      INSERT INTO temp.d27_live SELECT 'episode',id FROM main.conversation_episodes;")?;
    r.vectors = tx.execute(
        "DELETE FROM main.memory_vectors AS v WHERE NOT EXISTS(
        SELECT 1 FROM temp.d27_live s WHERE s.kind=v.kind AND s.id=v.ref_id)",
        [],
    )?;
    // Only reject stale source rows in SQLite. Preserve the exact bytes of
    // valid chunks and vectors. No PostgreSQL projection maintenance here.
    if has(tx, "document_chunk_vectors")? {
        if !has(tx, "document_chunks")? {
            return Err(Error::Integrity);
        }
        r.vectors+=tx.execute("DELETE FROM main.document_chunk_vectors AS v
          WHERE NOT EXISTS(SELECT 1 FROM temp.d27_live s WHERE s.kind='document' AND s.id=v.document_id)
          OR NOT EXISTS(SELECT 1 FROM main.document_chunks c WHERE c.document_id=v.document_id AND c.chunk_index=v.chunk_index)",[])?;
    }
    if has(tx, "document_chunks")? {
        r.chunks = tx.execute(
            "DELETE FROM main.document_chunks AS c WHERE NOT EXISTS(
          SELECT 1 FROM temp.d27_live s WHERE s.kind='document' AND s.id=c.document_id)",
            [],
        )?;
    }
    if has(tx, "matter_vectors")? {
        r.vectors+=tx.execute("DELETE FROM main.matter_vectors AS v WHERE NOT EXISTS(
          SELECT 1 FROM temp.d27_live s WHERE s.kind IN ('document','workspace_memory') AND s.id=v.document_id)",[])?;
    }
    if has(tx, "matter_pages")? {
        tx.execute(
            "DELETE FROM main.matter_pages AS p WHERE NOT EXISTS(
          SELECT 1 FROM temp.d27_live s WHERE s.kind='document' AND s.id=p.document_id)",
            [],
        )?;
    }
    tx.execute_batch("DROP TABLE temp.d27_live")?;
    Ok(())
}

fn prune_mirrors(tx: &Connection) -> Result<usize> {
    let mut refs=tx.prepare("SELECT DISTINCT n.source_ref FROM main.workspace_memories n
        JOIN temp.d27_hidden h ON h.kind='note' AND h.id=n.id WHERE n.source_ref LIKE 'doc:nexagent-%'")?;
    let mut docs = BTreeSet::new();
    for raw in refs.query_map([], |r| r.get::<_, String>(0))? {
        let raw = raw?;
        let doc = raw.split(':').nth(1).ok_or(Error::Integrity)?;
        if doc
            .strip_prefix("nexagent-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            docs.insert(doc.to_owned());
        }
    }
    for id in &docs {
        let mut statements=tx.prepare("WITH notes AS (
          SELECT n.id,n.content FROM main.workspace_memories n
           WHERE (n.source_ref='doc:'||?1 OR substr(n.source_ref,1,length(?1)+5)='doc:'||?1||':')
             AND (n.status='active' OR n.id IN (SELECT id FROM temp.d27_hidden WHERE kind='note'))
        ), versions AS (
           SELECT id,content FROM notes UNION ALL
           SELECT n.id,v.content FROM notes n JOIN main.workspace_memory_versions v ON n.id=v.memory_id
        ) SELECT id IN (SELECT id FROM temp.d27_hidden WHERE kind='note'),content FROM versions")?;
        let mut removed = BTreeSet::new();
        let mut keep = BTreeSet::new();
        for item in
            statements.query_map([id], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, String>(1)?)))?
        {
            let (gone, raw) = item?;
            let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                if gone {
                    removed.insert(text);
                } else {
                    keep.insert(text);
                }
            }
        }
        let mut rows=tx.prepare("SELECT NULL,content FROM main.memory_content WHERE document_id=?1
              UNION ALL SELECT version,content FROM main.memory_document_versions WHERE document_id=?1")?;
        let versions = rows
            .query_map([id], |r| {
                Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (version, raw) in versions {
            let clean = scrub_decisions(&raw, &removed, &keep);
            if clean == raw {
                continue;
            }
            let digest = hash(&clean);
            if let Some(version) = version {
                tx.execute("UPDATE main.memory_document_versions SET content=?1,content_hash=?2 WHERE document_id=?3 AND version=?4",
                    params![clean,digest,id,version])?;
            } else {
                tx.execute(
                    "UPDATE main.memory_content SET content=? WHERE document_id=?",
                    params![clean, id],
                )?;
                tx.execute(
                    "UPDATE main.memory_documents SET summary='',content_hash=? WHERE id=?",
                    params![digest, id],
                )?;
                tx.execute("INSERT INTO temp.d27_changed VALUES(?)", [id])?;
            }
        }
    }
    Ok(tx.query_row("SELECT count(*) FROM temp.d27_changed", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    const LEGACY: &str = include_str!("../../../../../fixtures/D27/legacy.sql");
    fn count(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
    #[test]
    fn staging_preserves_valid_chunks_and_filters_withdrawn_sources() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(LEGACY).unwrap();
        db.execute_batch(r#"
          CREATE TABLE agent_messages(id TEXT PRIMARY KEY,task_id TEXT,conversation_id TEXT,created_at INTEGER,content TEXT,deleted_at INTEGER);
          CREATE TABLE kb_books(id TEXT PRIMARY KEY,status TEXT);
          INSERT INTO kb_books VALUES('gone','deleted');
          CREATE TABLE bots(id TEXT PRIMARY KEY,status TEXT);
          INSERT INTO bots VALUES('dead','deleted');
          INSERT INTO assistant_working_notes VALUES('dead','removed','t',1,1);
          INSERT INTO memory_documents(id,status,source_json,title,summary,content_hash,book_id) VALUES('page','active','{}','removed','removed','old','gone');
          INSERT INTO memory_content VALUES('page','removed');
          CREATE TABLE message_deletion_jobs(message_ids TEXT,completed_at INTEGER);
          CREATE TABLE tool_calls(id TEXT PRIMARY KEY,task_id TEXT);
          CREATE TABLE document_chunks(document_id TEXT,chunk_index INTEGER,content TEXT,PRIMARY KEY(document_id,chunk_index));
          CREATE TABLE document_chunk_vectors(document_id TEXT,chunk_index INTEGER,vector BLOB);
          CREATE TABLE matter_vectors(document_id TEXT,vector BLOB);
          CREATE TABLE matter_pages(document_id TEXT,open TEXT);
          INSERT INTO agent_messages VALUES('deleted','gone','c',2,'removed',3),('review','open','d',3,'reviewing',NULL);
          INSERT INTO message_deletion_jobs VALUES('["review"]',NULL);
          INSERT INTO tool_calls VALUES('call','forgotten');
          INSERT INTO memory_forgotten_tasks VALUES('forgotten');
          INSERT INTO memory_documents(id,status,source_json,title,summary,content_hash) VALUES
            ('live','active','{}','live','live','original'),('retired','deleted','{}','removed','removed','old'),
            ('task','active','{"callId":"call"}','removed','removed','old'),
            ('nexagent-a2','active','{}','decisions','removed','old');
          INSERT INTO memory_content VALUES('live','live'),('retired','removed'),('task','removed'),('nexagent-a2','- 2026-12-01 · removed
- 2026-12-02 · retained');
          INSERT INTO memory_document_versions SELECT document_id,1,content,'title','digest' FROM memory_content;
          INSERT INTO workspace_memories(id,status,content,source_ref,superseded_by) VALUES
            ('old','superseded','removed','doc:nexagent-a2:v1','new'),
            ('new','active','removed','doc:nexagent-a2:v2',NULL),
            ('sibling','active','retained','doc:nexagent-a2:v2',NULL),
            ('linked','active','removed','doc:retired:turn',NULL);
          INSERT INTO workspace_memory_versions(memory_id,version,content) SELECT id,1,content FROM workspace_memories;
          INSERT INTO conversation_episodes(id,conversation_id,started_at,ended_at,refs_json,summary) VALUES('episode','c',1,3,'[]','removed');
          INSERT INTO assistant_memories(id,status,title,content,refs_json) VALUES
            ('review','active','test','removed','[{"id":"review"}]'),
            ('retired','retired','test','removed','[]'),('absent','active','test','removed','[{"id":"absent"}]'),
            ('parent','active','test','removed','[]'),('child','active','test','removed','[{"id":"episode:episode"}]'),
            ('history','active','test','removed','[]');
          INSERT INTO assistant_memory_versions(id,version,content,refs_json) VALUES ('history',1,'removed','[{"id":"deleted"}]');
          INSERT INTO assistant_topic_evidence VALUES('parent','child',1);
          INSERT INTO document_chunks SELECT document_id,0,content FROM memory_content;
          INSERT INTO document_chunk_vectors SELECT document_id,0,x'0000803f' FROM memory_content;
          INSERT INTO document_chunk_vectors VALUES('live',99,x'0000803f');
          INSERT INTO matter_pages SELECT document_id,content FROM memory_content;
          INSERT INTO matter_vectors SELECT document_id,x'0000803f' FROM memory_content;
          INSERT INTO memory_vectors(kind,ref_id,vector) SELECT 'memory',id,x'0000803f' FROM assistant_memories;
          INSERT INTO memory_vectors(kind,ref_id,vector) SELECT 'document',id,x'0000803f' FROM memory_documents;
          INSERT INTO memory_vectors(kind,ref_id,vector) SELECT 'workspace_memory',id,x'0000803f' FROM workspace_memories;
          INSERT INTO memory_vectors(kind,ref_id,vector) VALUES('episode','episode',x'0000803f');
          CREATE TRIGGER sync_trigger AFTER UPDATE ON memory_documents BEGIN DELETE FROM memory_content WHERE document_id='live'; END;
        "#).unwrap();
        let mut staging = Connection::open_in_memory().unwrap();
        let pending = JournalEntry {
            id: "j".into(),
            plan: ForgetPlan {
                workspace_memories: vec!["old".into()],
                ..Default::default()
            },
        };
        let r = prepare_memory_snapshot(&db, &mut staging, &[pending]).unwrap();
        assert_eq!(
            (
                r.documents,
                r.notes,
                r.memories,
                r.episodes,
                r.mirrors,
                r.chunks
            ),
            (3, 3, 6, 1, 1, 4)
        );
        assert_eq!(
            count(&staging, "SELECT count(*) FROM main.memory_vectors"),
            2
        );
        assert_eq!(
            count(
                &staging,
                "SELECT count(*) FROM main.memory_vectors WHERE ref_id IN ('live','sibling') AND vector=x'0000803f'"
            ),
            2
        );
        assert_eq!(
            count(
                &staging,
                "SELECT count(*) FROM main.assistant_working_notes"
            ),
            0
        );
        for table in ["main.document_chunk_vectors", "main.matter_vectors"] {
            assert_eq!(count(&staging, &format!("SELECT count(*) FROM {table}")), 1);
            assert_eq!(
                count(
                    &staging,
                    &format!(
                        "SELECT count(*) FROM {table} WHERE document_id='live' AND vector=x'0000803f'"
                    )
                ),
                1
            );
        }
        for table in [
            "main.memory_content",
            "main.memory_document_versions",
            "main.workspace_memories",
            "main.workspace_memory_versions",
            "main.assistant_memories",
            "main.assistant_memory_versions",
            "main.document_chunks",
        ] {
            assert_eq!(
                count(
                    &staging,
                    &format!("SELECT count(*) FROM {table} WHERE content LIKE '%removed%'")
                ),
                0,
                "{table}"
            );
        }
        assert_eq!(
            count(
                &staging,
                "SELECT count(*) FROM main.memory_content WHERE document_id='live' AND content='live'"
            ),
            1
        );
        assert_eq!(
            count(
                &staging,
                "SELECT count(*) FROM main.memory_content WHERE document_id='nexagent-a2' AND content='- 2026-12-02 · retained'"
            ),
            1
        );
        assert_eq!(
            count(
                &staging,
                "SELECT count(*) FROM main.memory_forget_rules WHERE id='j' AND status='pending'"
            ),
            1
        );
        assert_eq!(count(&db, "SELECT count(*) FROM main.document_chunks"), 5);
        assert!(matches!(
            prepare_memory_snapshot(&db, &mut staging, &[]),
            Err(Error::Integrity)
        ));
    }
}
